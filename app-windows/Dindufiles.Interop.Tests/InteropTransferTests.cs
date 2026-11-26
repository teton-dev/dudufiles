using Dindufiles.Interop;

namespace Dindufiles.Interop.Tests;

/// <summary>Real transfers through P/Invoke: catches marshalling bugs the Rust tests can't.</summary>
public sealed class InteropTransferTests : IDisposable
{
    private readonly string _dir = Directory.CreateTempSubdirectory("dindu-interop-").FullName;

    public void Dispose()
    {
        try { Directory.Delete(_dir, recursive: true); } catch (IOException) { }
    }

    private DinduClient NewClient(string name) => DinduClient.Create(Path.Combine(_dir, name + ".key"));

    private static DinduEvent WaitFor(DinduClient c, ulong op, string kind, List<DinduEvent> seen)
    {
        var deadline = DateTime.UtcNow.AddSeconds(30);
        while (DateTime.UtcNow < deadline)
        {
            while (c.TryPollEvent(out var ev))
            {
                seen.Add(ev!);
                if (ev!.Op != op) continue;
                if (ev.Kind == kind) return ev;
                if (ev.IsTerminal) throw new Xunit.Sdk.XunitException($"op {op} ended with {ev.Kind} ({ev.Error}) while waiting for {kind}");
            }
            Thread.Sleep(10);
        }
        throw new TimeoutException($"waiting for {kind}");
    }

    /// <summary>127.0.0.1 with the sender's IPv4 port, so the test does not depend on LAN interfaces.</summary>
    private static string[] Loopback(DinduEvent ticket)
    {
        string v4 = ticket.Addresses!.First(a => !a.StartsWith('['));
        return [$"127.0.0.1:{v4[(v4.LastIndexOf(':') + 1)..]}"];
    }

    [Fact]
    public void DeviceIdIsStableAndHex()
    {
        string id;
        using (var a = NewClient("a")) id = a.DeviceId;
        using var again = NewClient("a");
        Assert.Equal(64, id.Length);
        Assert.Matches("^[0-9a-f]{64}$", id);
        Assert.Equal(id, again.DeviceId);
    }

    [Fact]
    public void SendAndReceiveUnicodeFolder()
    {
        string src = Path.Combine(_dir, "Fotos ünïcødé 📷");
        Directory.CreateDirectory(Path.Combine(src, "sub"));
        File.WriteAllText(Path.Combine(src, "notes.txt"), "héllo");
        var big = new byte[2 * 1024 * 1024 + 3];
        Random.Shared.NextBytes(big);
        File.WriteAllBytes(Path.Combine(src, "sub", "data.bin"), big);
        string dest = Path.Combine(_dir, "inbox");

        using var sender = NewClient("s");
        using var receiver = NewClient("r");
        var (ss, rs) = (new List<DinduEvent>(), new List<DinduEvent>());

        ulong send = sender.StartSend([src], 5);
        Assert.Throws<DinduException>(() => sender.StartSend([src], 5)); // one invitation at a time
        var ticket = WaitFor(sender, send, "ticket", ss);
        Assert.StartsWith("dindu1", ticket.Ticket);
        Assert.Equal(2UL, ticket.Files);

        ulong recv = receiver.StartReceive(ticket.Ticket!, dest, ConflictPolicy.Rename, Loopback(ticket));
        var offer = WaitFor(receiver, recv, "offer", rs);
        Assert.Equal(sender.DeviceId, offer.Sender);
        Assert.Contains(offer.Entries!, e => e.Path == @"Fotos ünïcødé 📷\sub\data.bin" && e.Size == (ulong)big.Length);
        Assert.True(receiver.Respond(recv, accept: true));

        var done = WaitFor(receiver, recv, "completed", rs);
        Assert.Equal(2UL, done.Files);
        Assert.False(receiver.TryGetProgress(recv, out _)); // finished ops are released
        WaitFor(sender, send, "completed", ss);

        Assert.Equal("héllo", File.ReadAllText(Path.Combine(dest, "Fotos ünïcødé 📷", "notes.txt")));
        Assert.Equal(big, File.ReadAllBytes(Path.Combine(dest, "Fotos ünïcødé 📷", "sub", "data.bin")));
    }

    [Fact]
    public void InvalidTicketFailsOnce()
    {
        using var c = NewClient("x");
        var seen = new List<DinduEvent>();
        ulong op = c.StartReceive("not-a-ticket", _dir, ConflictPolicy.Rename);
        var failed = WaitFor(c, op, "failed", seen);
        Assert.Contains("invalid invitation", failed.Error);
        Thread.Sleep(200);
        while (c.TryPollEvent(out var ev)) seen.Add(ev!);
        Assert.Single(seen, e => e.Op == op && e.IsTerminal);
    }

    [Fact]
    public void DisposeWithRunningOperationsIsBoundedAndClean()
    {
        var c = NewClient("d");
        c.StartSend([_dir], 5);
        var sw = System.Diagnostics.Stopwatch.StartNew();
        c.Dispose();
        Assert.True(sw.Elapsed < TimeSpan.FromSeconds(10), $"dispose took {sw.Elapsed}");
    }
}
