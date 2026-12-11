using System.Text.Json;
using System.Text.Json.Serialization;

namespace Dindufiles.Interop;

public enum ConflictPolicy
{
    Rename = 0,
    Skip = 1,
    Fail = 2,
}

public sealed class DinduException(string message, int code) : Exception(message)
{
    public int Code { get; } = code;
}

public readonly record struct TransferProgress(ulong Bytes, ulong TotalBytes, ulong Files, ulong TotalFiles);

public sealed record OfferEntry(string Path, bool Dir, ulong Size);

/// <summary>
/// One event from the core. <see cref="Kind"/> is one of: ticket, connected, path_changed,
/// attempt_rejected, connection_lost, offer, completed, declined, cancelled, failed. Fields not
/// used by a kind are null. Ticket events contain the invitation secret: never log them.
/// </summary>
public sealed record DinduEvent
{
    public ulong Op { get; init; }
    public string Kind { get; init; } = "";
    public string? Ticket { get; init; }
    public string[]? Addresses { get; init; }
    /// <summary>Relay server in the invitation (ticket events), if relays are enabled and reachable.</summary>
    public string? Relay { get; init; }
    public ulong? Files { get; init; }
    public ulong? TotalBytes { get; init; }
    public ulong? Bytes { get; init; }
    public ulong? ElapsedMs { get; init; }
    public ulong? Skipped { get; init; }
    public ulong? More { get; init; }
    public string? Peer { get; init; }
    public string? Sender { get; init; }
    public string? Path { get; init; }
    public string? Reason { get; init; }
    public string? Error { get; init; }
    public OfferEntry[]? Entries { get; init; }

    [JsonIgnore]
    public bool IsTerminal => Kind is "completed" or "declined" or "cancelled" or "failed";
}

/// <summary>
/// Source-generated (reflection-free) JSON for the FFI boundary, so the app can be
/// published trimmed. The core emits snake_case field names.
/// </summary>
[JsonSourceGenerationOptions(PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower)]
[JsonSerializable(typeof(DinduEvent))]
[JsonSerializable(typeof(string[]))]
internal sealed partial class InteropJson : JsonSerializerContext;

/// <summary>
/// Managed wrapper over the native client. All methods are non-blocking and may be
/// called from the UI thread, except <see cref="Dispose"/>, which cancels running
/// operations and waits a few seconds for partial files to be cleaned up.
/// </summary>
public sealed class DinduClient : IDisposable
{
    private readonly ClientHandle _handle;
    private byte[] _eventBuf = new byte[4096];

    private DinduClient(ClientHandle handle)
    {
        _handle = handle;
        DeviceId = ReadDeviceId();
    }

    public string DeviceId { get; }

    /// <param name="identityPath">Identity file; null for %APPDATA%\Dindufiles\identity.key.</param>
    /// <param name="port">UDP port for incoming connections (0 = random).</param>
    /// <param name="useRelays">
    /// Use public relay servers for NAT traversal (connections across the internet) and as a
    /// fallback path. False: direct connections only, and no third-party servers are contacted.
    /// </param>
    public static DinduClient Create(string? identityPath = null, ushort port = 0, bool useRelays = false)
    {
        uint abi = Native.dindu_abi_version();
        if (abi != Native.ExpectedAbiVersion)
            throw new DinduException($"dindu_ffi ABI {abi} does not match expected {Native.ExpectedAbiVersion}", Native.Internal);
        Check(Native.dindu_client_new(identityPath, port, useRelays, out nint h), "create client");
        return new DinduClient(new ClientHandle(h));
    }

    public ulong StartSend(IEnumerable<string> paths, uint expiresMinutes)
    {
        string json = JsonSerializer.Serialize(paths.ToArray(), InteropJson.Default.StringArray);
        Check(Native.dindu_send_start(_handle, json, expiresMinutes, out ulong op), "start send");
        return op;
    }

    public ulong StartReceive(string ticket, string destDir, ConflictPolicy conflict, IEnumerable<string>? extraAddresses = null)
    {
        string? extra = extraAddresses is null ? null : JsonSerializer.Serialize(extraAddresses.ToArray(), InteropJson.Default.StringArray);
        Check(Native.dindu_receive_start(_handle, ticket.Trim(), destDir, (int)conflict, extra, out ulong op), "start receive");
        return op;
    }

    /// <returns>False if there is no pending offer for this operation.</returns>
    public bool Respond(ulong op, bool accept) => Native.dindu_respond(_handle, op, accept) == Native.Ok;

    /// <returns>False if the operation already finished.</returns>
    public bool Cancel(ulong op) => Native.dindu_cancel(_handle, op) == Native.Ok;

    /// <summary>
    /// Caps the combined upload and download rate of all operations, including
    /// running ones, in bytes per second (0 = unlimited; non-zero values below
    /// 16 KiB/s are raised to 16 KiB/s).
    /// </summary>
    public void SetRateLimits(ulong uploadBytesPerSecond, ulong downloadBytesPerSecond) =>
        Check(Native.dindu_set_rate_limits(_handle, uploadBytesPerSecond, downloadBytesPerSecond), "set speed limits");

    public bool TryGetProgress(ulong op, out TransferProgress progress)
    {
        int rc = Native.dindu_progress(_handle, op, out var p);
        progress = new TransferProgress(p.Bytes, p.TotalBytes, p.Files, p.TotalFiles);
        return rc == Native.Ok;
    }

    public unsafe bool TryPollEvent(out DinduEvent? ev)
    {
        ev = null;
        while (true)
        {
            int rc;
            nuint len;
            fixed (byte* p = _eventBuf)
                rc = Native.dindu_poll_event(_handle, p, (nuint)_eventBuf.Length, out len);
            if (rc == Native.NoEvent) return false;
            if (rc == Native.BufferTooSmall)
            {
                _eventBuf = new byte[(int)len];
                continue;
            }
            Check(rc, "poll event");
            ev = JsonSerializer.Deserialize(_eventBuf.AsSpan(0, (int)len), InteropJson.Default.DinduEvent)
                 ?? throw new DinduException("empty event", Native.Internal);
            return true;
        }
    }

    public void Dispose() => _handle.Dispose();

    private unsafe string ReadDeviceId()
    {
        Span<byte> buf = stackalloc byte[128];
        nuint len;
        fixed (byte* p = buf)
            Check(Native.dindu_device_id(_handle, p, (nuint)buf.Length, out len), "read device id");
        return System.Text.Encoding.UTF8.GetString(buf[..(int)len]);
    }

    private static void Check(int rc, string what)
    {
        if (rc == Native.Ok) return;
        string reason = rc switch
        {
            Native.InvalidArg => "invalid argument",
            Native.NotFound => "not found",
            Native.Busy => "too many transfers are running; wait for one to finish",
            Native.Io => "could not read or create the device identity",
            Native.Internal => "internal error",
            _ => $"error {rc}",
        };
        throw new DinduException($"Could not {what}: {reason}", rc);
    }
}
