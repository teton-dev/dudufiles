using Dindufiles.App.Controls;
using Dindufiles.App.Services;
using Dindufiles.Interop;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.ApplicationModel.DataTransfer;
using Windows.Graphics;

namespace Dindufiles.App;

public sealed partial class MainWindow : Window
{
    private const double BytesPerMegabyte = 1024 * 1024; // binary, as Format shows sizes
    private readonly TransferHub _hub;
    private readonly AppSettings _settings;
    private bool _closeConfirmed;
    private bool _confirmingClose;
    private bool _loadingLimits;
    /// <summary>WinUI throws if a second dialog is opened while one is showing.</summary>
    private readonly SemaphoreSlim _dialogTurn = new(1, 1);
    private ContentDialog? _offerDialog;
    private readonly CancellationTokenSource _closing = new();
    private static readonly TimeSpan UpdateCheckInterval = TimeSpan.FromDays(1);
    private const int UpdateSummaryChars = 280;
    private string? _noticeVersion;

    public MainWindow(TransferHub hub, AppSettings settings)
    {
        _hub = hub;
        _settings = settings;
        InitializeComponent();
        Title = $"{AppInfo.DisplayName} {AppInfo.Version}";
        TitleText.Text = AppInfo.DisplayName;
        DeviceText.Text = Format.ShortId(hub.DeviceId);
        SendPage.Attach(hub, ShowTransfer);
        ReceivePage.Attach(hub, ShowTransfer);
        ApplyLimits();
        // Filling the boxes fires ValueChanged; ignore it, or the first box would be
        // read together with the second box's default and overwrite the saved value.
        _loadingLimits = true;
        UploadLimitBox.Value = ToMegabytes(_settings.UploadLimitBytesPerSecond);
        DownloadLimitBox.Value = ToMegabytes(_settings.DownloadLimitBytesPerSecond);
        RelaySwitch.IsOn = _settings.UseRelays;
        NearbySwitch.IsOn = _settings.LanDiscovery;
        UpdatesSwitch.IsOn = _settings.UpdateChecks;
        _loadingLimits = false;
        _hub.NearbyPeersChanged += SendPage.SetNearbyPeers;
        _hub.IncomingRequest += OnIncomingRequest;
        _hub.DiscoveryFailed += ShowDiscoveryFailure;
        ApplyDiscovery();
        AppWindow.Resize(new SizeInt32(900, 760));
        AppWindow.SetIcon(Path.Combine(AppContext.BaseDirectory, "Assets", "AppIcon.ico"));
        AppWindow.Closing += OnClosing;
        Closed += (_, _) =>
        {
            _closing.Cancel();
            _hub.Dispose();
        };
        UpdateLink.NavigateUri = UpdateChecker.ReleasesUrl;
        _ = CheckForUpdateAsync();
    }

    private void OnUpdatesToggled(object sender, RoutedEventArgs e)
    {
        if (_loadingLimits || UpdatesSwitch.IsOn == _settings.UpdateChecks) return;
        _settings.UpdateChecks = UpdatesSwitch.IsOn;
        TrySaveSettings();
        if (_settings.UpdateChecks) _ = CheckForUpdateAsync();
        else UpdateBar.IsOpen = false;
    }

    /// <summary>
    /// Tells the user once per version when a newer release exists. A check that cannot
    /// complete (offline, no release published yet, an unreadable file) is not something
    /// the user can act on, so it ends quietly and is tried again at the next launch.
    /// </summary>
    private async Task CheckForUpdateAsync()
    {
        if (!_settings.UpdateChecks || WindowsShell.IsPackaged()) return;
        if (_settings.LastUpdateCheck is { } last && DateTimeOffset.UtcNow - last < UpdateCheckInterval) return;
        if (!Version.TryParse(AppInfo.Version, out var installed)) return;
        WhatsNew latest;
        try
        {
            latest = await UpdateChecker.FetchLatestAsync(
                AppInfo.DisplayName, AppInfo.Version, UpdateChecker.WhatsNewUrl, _closing.Token);
        }
        catch (Exception e) when (e is HttpRequestException or TaskCanceledException or InvalidDataException or FormatException)
        {
            return;
        }
        _settings.LastUpdateCheck = DateTimeOffset.UtcNow;
        TrySaveSettings();
        if (!_settings.UpdateChecks || !latest.IsNewerThan(installed) || latest.Version.ToString() == _settings.DismissedUpdate) return;
        _noticeVersion = latest.Version.ToString();
        UpdateBar.Title = $"{AppInfo.DisplayName} {_noticeVersion} is available";
        UpdateBar.Message = latest.Summary(UpdateSummaryChars);
        UpdateBar.IsOpen = true;
    }

    private void OnUpdateBarClosed(InfoBar sender, InfoBarClosedEventArgs args)
    {
        // Turning the setting off also closes the bar; only the user's own close dismisses.
        if (args.Reason != InfoBarCloseReason.CloseButton || _noticeVersion is null) return;
        _settings.DismissedUpdate = _noticeVersion;
        TrySaveSettings();
    }

    /// <summary>Adds a started transfer at the top of the list.</summary>
    private void ShowTransfer(TransferCard card)
    {
        card.Dismissed += (_, _) =>
        {
            TransferList.Children.Remove(card);
            TransfersHeader.Visibility = TransferList.Children.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        };
        TransferList.Children.Insert(0, card);
        TransfersHeader.Visibility = Visibility.Visible;
    }

    private static double ToMegabytes(ulong bytesPerSecond) =>
        bytesPerSecond == 0 ? double.NaN : Math.Round(bytesPerSecond / BytesPerMegabyte, 3);

    private static ulong ToBytesPerSecond(double megabytes) =>
        double.IsNaN(megabytes) || megabytes <= 0 ? 0 : (ulong)Math.Round(megabytes * BytesPerMegabyte);

    private void OnLimitChanged(NumberBox sender, NumberBoxValueChangedEventArgs args)
    {
        if (_loadingLimits) return;
        ulong up = ToBytesPerSecond(UploadLimitBox.Value), down = ToBytesPerSecond(DownloadLimitBox.Value);
        if (up == _settings.UploadLimitBytesPerSecond && down == _settings.DownloadLimitBytesPerSecond) return;
        _settings.UploadLimitBytesPerSecond = up;
        _settings.DownloadLimitBytesPerSecond = down;
        ApplyLimits();
        // The limits still apply for this session; only remembering them can fail.
        if (!TrySaveSettings()) LimitsText.Text += " (not saved)";
    }

    private bool TrySaveSettings()
    {
        try
        {
            _settings.Save();
            return true;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return false;
        }
    }

    private void OnNearbyToggled(object sender, RoutedEventArgs e)
    {
        if (_loadingLimits || NearbySwitch.IsOn == _settings.LanDiscovery) return;
        _settings.LanDiscovery = NearbySwitch.IsOn;
        NearbyNote.Visibility = Visibility.Collapsed;
        ApplyDiscovery();
        if (!TrySaveSettings()) ShowNearbyNote("Could not save this setting.");
    }

    private void ApplyDiscovery()
    {
        SendPage.SetNearbyVisible(_settings.LanDiscovery);
        try
        {
            // The DNS host name keeps the PC name's case and length; the
            // NetBIOS name (Environment.MachineName) is cut to 15 characters.
            if (_settings.LanDiscovery) _hub.StartDiscovery(System.Net.Dns.GetHostName());
            else _hub.StopDiscovery();
        }
        catch (Exception ex) when (ex is DinduException or System.Net.Sockets.SocketException)
        {
            ShowDiscoveryFailure(ex.Message);
        }
    }

    private void ShowDiscoveryFailure(string error)
    {
        string note = $"Nearby PCs is not working: {error}";
        ShowNearbyNote(note);
        SendPage.SetNearbyFailure(note);
    }

    private void ShowNearbyNote(string note)
    {
        NearbyNote.Text = note;
        NearbyNote.Visibility = Visibility.Visible;
    }

    private void OnIncomingRequest(DinduEvent request)
    {
        TransferCard card;
        try
        {
            card = TransferCard.StartIncoming(_hub, request, ReceivePage.Destination, ReceivePage.Conflict);
        }
        catch (DinduException)
        {
            // Discovery was just turned off, or too many transfers are running.
            return;
        }
        // Listed only once there is an offer: any device on the network can send a
        // request, and one that comes to nothing must leave nothing behind.
        card.IncomingOffer += offered =>
        {
            ShowTransfer(offered);
            ShowIncomingOffer(offered);
        };
    }

    private async void ShowIncomingOffer(TransferCard card)
    {
        WindowsShell.DemandAttention(this);
        await _dialogTurn.WaitAsync();
        try
        {
            // Answered on the card, or ended, while another dialog was showing; or
            // the window is closing, whose confirmation must not wait behind offers.
            if (!card.AwaitingDecision || _confirmingClose || _closeConfirmed) return;
            var dialog = card.CreateOfferDialog();
            dialog.XamlRoot = Root.XamlRoot;
            void Close() => dialog.Hide();
            card.OfferClosed += Close;
            _offerDialog = dialog;
            var answer = await dialog.ShowAsync();
            card.OfferClosed -= Close;
            _offerDialog = null;
            if (answer == ContentDialogResult.Primary) card.Respond(true);
            else if (answer == ContentDialogResult.Secondary) card.Respond(false);
        }
        finally
        {
            _dialogTurn.Release();
        }
    }

    private void OnRelayToggled(object sender, RoutedEventArgs e)
    {
        if (_loadingLimits || RelaySwitch.IsOn == _settings.UseRelays) return;
        _settings.UseRelays = RelaySwitch.IsOn;
        // The endpoint is bound once per run; the choice applies after a restart.
        RelayRestartNote.Visibility = Visibility.Visible;
        if (!TrySaveSettings()) RelayRestartNote.Text = "Could not save this setting.";
    }

    private void ApplyLimits()
    {
        ulong up = _settings.UploadLimitBytesPerSecond, down = _settings.DownloadLimitBytesPerSecond;
        _hub.SetRateLimits(up, down);
        LimitsText.Text = up == 0 && down == 0
            ? "No speed limit"
            : $"\u2191 {(up == 0 ? "\u221e" : Format.Speed(up))}  \u2193 {(down == 0 ? "\u221e" : Format.Speed(down))}";
    }

    private void OnTabChanged(SelectorBar sender, SelectorBarSelectionChangedEventArgs args)
    {
        bool send = sender.SelectedItem == SendTab;
        SendPage.Visibility = send ? Visibility.Visible : Visibility.Collapsed;
        ReceivePage.Visibility = send ? Visibility.Collapsed : Visibility.Visible;
    }

    private void OnCopyDeviceId(object sender, RoutedEventArgs e)
    {
        var data = new DataPackage();
        data.SetText(_hub.DeviceId);
        Clipboard.SetContent(data);
    }

    private async void OnClosing(AppWindow sender, AppWindowClosingEventArgs args)
    {
        if (_closeConfirmed || !_hub.HasActiveOperations) return;
        args.Cancel = true;
        if (_confirmingClose) return;
        _confirmingClose = true;
        var dialog = new ContentDialog
        {
            XamlRoot = Root.XamlRoot,
            Title = "Cancel active transfers?",
            Content = "Closing stops every running transfer. Partially received files are removed, and open invitations stop working.",
            PrimaryButtonText = "Cancel transfers and close",
            CloseButtonText = "Keep open",
            DefaultButton = ContentDialogButton.Close,
        };
        _offerDialog?.Hide();
        await _dialogTurn.WaitAsync();
        ContentDialogResult answer;
        try
        {
            answer = await dialog.ShowAsync();
        }
        finally
        {
            _dialogTurn.Release();
            _confirmingClose = false;
        }
        if (answer == ContentDialogResult.Primary)
        {
            _closeConfirmed = true;
            AppWindow.Hide(); // hub disposal waits briefly for cleanup; don't look frozen
            Close();
        }
    }
}
