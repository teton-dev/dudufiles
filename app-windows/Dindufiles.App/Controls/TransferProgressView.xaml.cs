using Dindufiles.App.Services;
using Dindufiles.Interop;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace Dindufiles.App.Controls;

/// <summary>Progress, speed, ETA, file count and connection type for one transfer.</summary>
public sealed partial class TransferProgressView : UserControl
{
    private const double SpeedSmoothing = 0.3; // weight of the newest sample
    private DateTime _startedAt;
    private DateTime _lastSampleAt;
    private ulong _lastBytes;
    private double _smoothedSpeed;
    private bool _finished;

    public TransferProgressView() => InitializeComponent();

    public event EventHandler? CancelRequested;

    /// <summary>Resets the view for a new transfer.</summary>
    public void Begin(string state)
    {
        _startedAt = _lastSampleAt = DateTime.UtcNow;
        _lastBytes = 0;
        _smoothedSpeed = 0;
        _finished = false;
        StateText.Text = state;
        Bar.Value = 0;
        Bar.IsIndeterminate = true;
        Bar.ShowError = false;
        Bar.ShowPaused = false;
        AmountText.Text = SpeedText.Text = EtaText.Text = FilesText.Text = "—";
        ConnectionText.Text = "Connecting…";
        CancelButton.Visibility = Visibility.Visible;
    }

    public void SetState(string state) => StateText.Text = state;

    public void SetConnection(string description) => ConnectionText.Text = description;

    public void Update(TransferProgress p)
    {
        if (_finished || p.TotalFiles == 0) return; // nothing accepted yet
        var now = DateTime.UtcNow;
        double dt = (now - _lastSampleAt).TotalSeconds;
        if (_lastBytes == 0 && p.Bytes > 0) _startedAt = now; // measure from first byte
        if (dt > 0)
        {
            double instant = Math.Max(0, (double)p.Bytes - _lastBytes) / dt;
            _smoothedSpeed = _smoothedSpeed == 0 ? instant : SpeedSmoothing * instant + (1 - SpeedSmoothing) * _smoothedSpeed;
        }
        _lastSampleAt = now;
        _lastBytes = p.Bytes;

        double fraction = p.TotalBytes == 0 ? 1 : (double)p.Bytes / p.TotalBytes;
        Bar.IsIndeterminate = false;
        Bar.Value = fraction * 100;
        AmountText.Text = $"{Format.Bytes(p.Bytes)} of {Format.Bytes(p.TotalBytes)} ({fraction:P0})";
        double avg = p.Bytes / Math.Max((now - _startedAt).TotalSeconds, 0.001);
        SpeedText.Text = p.Bytes == 0 ? "—" : $"{Format.Speed(_smoothedSpeed)} (average {Format.Speed(avg)})";
        EtaText.Text = _smoothedSpeed > 1 && p.Bytes < p.TotalBytes
            ? Format.Duration(TimeSpan.FromSeconds((p.TotalBytes - p.Bytes) / _smoothedSpeed))
            : "—";
        FilesText.Text = $"{p.Files} of {p.TotalFiles}";
    }

    /// <summary>Shows the final state and hides Cancel.</summary>
    public void Finish(string state, bool success, ulong? bytes = null, ulong? files = null)
    {
        // Progress polling stops at the terminal event, so show the final totals here.
        if (success && bytes is { } total) AmountText.Text = $"{Format.Bytes(total)} (100%)";
        if (success && files is { } n) FilesText.Text = $"{n} of {n}";
        _finished = true;
        StateText.Text = state;
        CancelButton.Visibility = Visibility.Collapsed;
        Bar.IsIndeterminate = false;
        Bar.ShowError = !success;
        if (success)
        {
            Bar.Value = 100;
            EtaText.Text = "—";
            // Measured from the first byte seen, so waiting for the peer doesn't count.
            if (bytes is { } b && _lastBytes > 0)
                SpeedText.Text = $"average {Format.Speed(b / Math.Max((DateTime.UtcNow - _startedAt).TotalSeconds, 0.001))}";
        }
    }

    private void OnCancelClick(object sender, RoutedEventArgs e) => CancelRequested?.Invoke(this, EventArgs.Empty);
}
