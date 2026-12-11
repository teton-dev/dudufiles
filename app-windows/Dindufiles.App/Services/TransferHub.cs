using Dindufiles.Interop;
using Microsoft.UI.Dispatching;

namespace Dindufiles.App.Services;

/// <summary>Callbacks for one operation; always invoked on the UI thread.</summary>
public sealed record OperationObserver(Action<DinduEvent> OnEvent, Action<TransferProgress> OnProgress);

/// <summary>
/// The app's single owner of the native client. One UI-thread timer polls events
/// and progress for all operations and routes them to their observers, so views
/// never call into the core from other threads or run their own pumps.
/// </summary>
public sealed class TransferHub : IDisposable
{
    private static readonly TimeSpan PumpInterval = TimeSpan.FromMilliseconds(100);
    private const int PumpsPerPeerRefresh = 10;
    private readonly DinduClient _client;
    private readonly DispatcherQueueTimer _timer;
    private readonly Dictionary<ulong, OperationObserver> _observers = [];
    private bool _disposed;
    private bool _discovering;
    private int _pumps;

    private TransferHub(DinduClient client, DispatcherQueue dispatcher)
    {
        _client = client;
        _timer = dispatcher.CreateTimer();
        _timer.Interval = PumpInterval;
        _timer.Tick += (_, _) => Pump();
        _timer.Start();
    }

    /// <param name="useRelays">Fixed for the client's lifetime (the endpoint binds once).</param>
    public static TransferHub Create(DispatcherQueue dispatcher, bool useRelays) =>
        new(DinduClient.Create(useRelays: useRelays), dispatcher);

    /// <summary>A nearby PC wants to send (an incoming event).</summary>
    public event Action<DinduEvent>? IncomingRequest;

    public event Action<string>? DiscoveryFailed;

    /// <summary>Raised about once a second while discovery is on.</summary>
    public event Action<NearbyPeer[]>? NearbyPeersChanged;

    public string DeviceId => _client.DeviceId;

    /// <inheritdoc cref="DinduClient.StartDiscovery"/>
    public void StartDiscovery(string name)
    {
        _client.StartDiscovery(name);
        _discovering = true;
    }

    public void StopDiscovery()
    {
        _discovering = false;
        _client.StopDiscovery();
        NearbyPeersChanged?.Invoke([]);
    }

    public ulong StartSendToPeer(IEnumerable<string> paths, string peerId, OperationObserver observer)
    {
        ulong op = _client.StartSendToPeer(paths, peerId);
        _observers[op] = observer;
        return op;
    }

    public ulong StartReceivePush(ulong request, string destDir, ConflictPolicy conflict, OperationObserver observer)
    {
        ulong op = _client.StartReceivePush(request, destDir, conflict);
        _observers[op] = observer;
        return op;
    }

    public bool HasActiveOperations => _observers.Count > 0;

    public ulong StartSend(IEnumerable<string> paths, uint expiresMinutes, OperationObserver observer)
    {
        ulong op = _client.StartSend(paths, expiresMinutes);
        _observers[op] = observer;
        return op;
    }

    public ulong StartReceive(string ticket, string destDir, ConflictPolicy conflict, OperationObserver observer)
    {
        ulong op = _client.StartReceive(ticket, destDir, conflict);
        _observers[op] = observer;
        return op;
    }

    public bool Respond(ulong op, bool accept) => _client.Respond(op, accept);

    public bool Cancel(ulong op) => _client.Cancel(op);

    /// <inheritdoc cref="DinduClient.SetRateLimits"/>
    public void SetRateLimits(ulong uploadBytesPerSecond, ulong downloadBytesPerSecond) =>
        _client.SetRateLimits(uploadBytesPerSecond, downloadBytesPerSecond);

    private void Pump()
    {
        // Registration happens on this thread right after Start*, so no event
        // can arrive for an operation before its observer exists.
        while (_client.TryPollEvent(out var ev))
        {
            // Events that belong to the client, not to an operation.
            if (ev!.Kind == "incoming") IncomingRequest?.Invoke(ev);
            if (ev.Kind == "discovery_failed") DiscoveryFailed?.Invoke(ev.Error ?? "unknown error");
            if (!_observers.TryGetValue(ev.Op, out var obs)) continue;
            if (ev.IsTerminal) _observers.Remove(ev.Op);
            obs.OnEvent(ev);
        }
        foreach (var (op, obs) in _observers)
        {
            if (_client.TryGetProgress(op, out var p)) obs.OnProgress(p);
        }
        if (_discovering && ++_pumps % PumpsPerPeerRefresh == 0)
            NearbyPeersChanged?.Invoke(_client.NearbyPeers());
    }

    /// <summary>Cancels everything and waits (bounded) for partial files to be cleaned up.</summary>
    public void Dispose()
    {
        if (_disposed) return;
        _disposed = true;
        _timer.Stop();
        _observers.Clear();
        _client.Dispose();
    }
}
