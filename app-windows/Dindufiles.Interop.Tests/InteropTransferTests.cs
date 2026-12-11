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

    /// <summary>Two invitations open at once from one client, both received, under a download limit.</summary>
    [Fact]
    public void ConcurrentSendsWithRateLimit()
    {
        var files = Enumerable.Range(0, 2).Select(i =>
        {
            string f = Path.Combine(_dir, $"f{i}.bin");
            File.WriteAllBytes(f, Enumerable.Repeat((byte)(i + 1), 3 * 1024 * 1024).ToArray());
            return f;
        }).ToArray();
        using var sender = NewClient("cs");
        using var receiver = NewClient("cr");
        receiver.SetRateLimits(0, 4 * 1024 * 1024); // 6 MiB total at 4 MiB/s: >= ~1.5 s
        var (ss, rs) = (new List<DinduEvent>(), new List<DinduEvent>());

        ulong[] sends = files.Select(f => sender.StartSend([f], 5)).ToArray();
        var tickets = sends.Select(op => WaitSeen(sender, op, "ticket", ss)).ToArray();
        Assert.NotEqual(tickets[0].Ticket, tickets[1].Ticket);
        ulong[] recvs = tickets.Select((t, i) =>
            receiver.StartReceive(t.Ticket!, Path.Combine(_dir, $"in{i}"), ConflictPolicy.Rename, Loopback(t))).ToArray();
        foreach (var r in recvs) WaitSeen(receiver, r, "offer", rs);
        var sw = System.Diagnostics.Stopwatch.StartNew();
        foreach (var r in recvs) Assert.True(receiver.Respond(r, accept: true));
        foreach (var r in recvs) WaitSeen(receiver, r, "completed", rs);
        Assert.True(sw.Elapsed >= TimeSpan.FromSeconds(1.2), $"limit not applied: {sw.Elapsed}");
        foreach (var s in sends) WaitSeen(sender, s, "completed", ss);
        for (int i = 0; i < 2; i++)
            Assert.Equal(File.ReadAllBytes(files[i]), File.ReadAllBytes(Path.Combine(_dir, $"in{i}", $"f{i}.bin")));
    }

    /// <summary>
    /// Two clients find each other by multicast and one sends to the other without a code.
    /// Needs an active IPv4 network adapter.
    /// </summary>
    [Fact]
    public void SendToANearbyPc()
    {
        string src = Path.Combine(_dir, "nearby.txt");
        File.WriteAllText(src, "hello neighbour");
        string dest = Path.Combine(_dir, "nearby-inbox");
        using var sender = NewClient("na");
        using var receiver = NewClient("nb");
        var (ss, rs) = (new List<DinduEvent>(), new List<DinduEvent>());
        sender.StartDiscovery("Sender PC");
        receiver.StartDiscovery("Receiver PC");

        var deadline = DateTime.UtcNow.AddSeconds(20);
        while (!sender.NearbyPeers().Any(p => p.Id == receiver.DeviceId && p.Name == "Receiver PC"))
        {
            Assert.True(DateTime.UtcNow < deadline, "the receiver was not discovered");
            Thread.Sleep(100);
        }

        ulong send = sender.StartSendToPeer([src], receiver.DeviceId);
        var incoming = WaitFor(receiver, 0, "incoming", rs);
        Assert.Equal("Sender PC", incoming.Name);
        Assert.Equal(sender.DeviceId, incoming.Peer);
        ulong recv = receiver.StartReceivePush(incoming.Request!.Value, dest, ConflictPolicy.Rename);
        Assert.Throws<DinduException>(() => receiver.StartReceivePush(incoming.Request!.Value, dest, ConflictPolicy.Rename));
        var offer = WaitFor(receiver, recv, "offer", rs);
        Assert.Equal(sender.DeviceId, offer.Sender);
        Assert.False(Directory.Exists(dest)); // nothing is saved before accepting
        WaitSeen(sender, send, "request_sent", ss);
        Assert.True(receiver.Respond(recv, accept: true));
        WaitFor(receiver, recv, "completed", rs);
        WaitSeen(sender, send, "completed", ss);
        Assert.Equal("hello neighbour", File.ReadAllText(Path.Combine(dest, "nearby.txt")));
        Assert.DoesNotContain(ss, e => e.Kind == "ticket");

        receiver.StopDiscovery();
        Assert.Empty(receiver.NearbyPeers());
    }

    /// <summary>Events of concurrent operations arrive in any order.</summary>
    private static DinduEvent WaitSeen(DinduClient c, ulong op, string kind, List<DinduEvent> seen) =>
        seen.FirstOrDefault(e => e.Op == op && e.Kind == kind) ?? WaitFor(c, op, kind, seen);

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
