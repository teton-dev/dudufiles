using System.Runtime.InteropServices;

namespace Dindufiles.Interop;

/// <summary>Raw imports of crates/dindu-ffi. Keep in sync with its ABI_VERSION.</summary>
internal static partial class Native
{
    private const string Lib = "dindu_ffi";
    public const uint ExpectedAbiVersion = 4;

    public const int Ok = 0;
    public const int NoEvent = 1;
    public const int BufferTooSmall = 2;
    public const int InvalidArg = -1;
    public const int NotFound = -2;
    public const int Busy = -3;
    public const int Internal = -4;
    public const int Io = -5;

    [StructLayout(LayoutKind.Sequential)]
    public struct DinduProgress
    {
        public ulong Bytes;
        public ulong TotalBytes;
        public ulong Files;
        public ulong TotalFiles;
    }

    [LibraryImport(Lib)]
    public static partial uint dindu_abi_version();

    [LibraryImport(Lib, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int dindu_client_new(string? identityPath, ushort port, [MarshalAs(UnmanagedType.U1)] bool useRelays, out nint client);

    [LibraryImport(Lib)]
    public static partial void dindu_client_free(nint client);

    [LibraryImport(Lib)]
    public static unsafe partial int dindu_device_id(ClientHandle client, byte* buf, nuint cap, out nuint len);

    [LibraryImport(Lib)]
    public static unsafe partial int dindu_poll_event(ClientHandle client, byte* buf, nuint cap, out nuint len);

    [LibraryImport(Lib)]
    public static partial int dindu_progress(ClientHandle client, ulong op, out DinduProgress progress);

    [LibraryImport(Lib)]
    public static partial int dindu_cancel(ClientHandle client, ulong op);

    [LibraryImport(Lib)]
    public static partial int dindu_set_rate_limits(ClientHandle client, ulong uploadBps, ulong downloadBps);

    [LibraryImport(Lib)]
    public static partial int dindu_respond(ClientHandle client, ulong op, [MarshalAs(UnmanagedType.U1)] bool accept);

    [LibraryImport(Lib, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int dindu_send_start(ClientHandle client, string pathsJson, uint expiresMin, out ulong op);

    [LibraryImport(Lib, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int dindu_receive_start(ClientHandle client, string ticket, string destDir, int conflict, string? extraAddrsJson, out ulong op);

    [LibraryImport(Lib, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int dindu_discovery_start(ClientHandle client, string name);

    [LibraryImport(Lib)]
    public static partial int dindu_discovery_stop(ClientHandle client);

    [LibraryImport(Lib)]
    public static unsafe partial int dindu_discovery_peers(ClientHandle client, byte* buf, nuint cap, out nuint len);

    [LibraryImport(Lib, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int dindu_send_to_peer(ClientHandle client, string pathsJson, string peerId, out ulong op);

    [LibraryImport(Lib, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int dindu_receive_push(ClientHandle client, ulong request, string destDir, int conflict, out ulong op);
}

/// <summary>Owns the native client; freeing it cancels operations and waits (bounded) for cleanup.</summary>
internal sealed class ClientHandle : SafeHandle
{
    public ClientHandle() : base(nint.Zero, ownsHandle: true) { }
    public ClientHandle(nint h) : base(nint.Zero, ownsHandle: true) => SetHandle(h);
    public override bool IsInvalid => handle == nint.Zero;
    protected override bool ReleaseHandle()
    {
        Native.dindu_client_free(handle);
        return true;
    }
}
