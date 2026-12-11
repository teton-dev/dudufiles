using Dindufiles.App.Controls;
using Dindufiles.App.Services;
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
    private bool _loadingLimits;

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
        _loadingLimits = false;
        AppWindow.Resize(new SizeInt32(900, 760));
        AppWindow.SetIcon(Path.Combine(AppContext.BaseDirectory, "Assets", "AppIcon.ico"));
        AppWindow.Closing += OnClosing;
        Closed += (_, _) => _hub.Dispose();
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
        try
        {
            _settings.Save();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // The limits still apply for this session; only remembering them failed.
            LimitsText.Text += " (not saved)";
        }
    }

    private void OnRelayToggled(object sender, RoutedEventArgs e)
    {
        if (_loadingLimits || RelaySwitch.IsOn == _settings.UseRelays) return;
        _settings.UseRelays = RelaySwitch.IsOn;
        // The endpoint is bound once per run; the choice applies after a restart.
        RelayRestartNote.Visibility = Visibility.Visible;
        try
        {
            _settings.Save();
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            RelayRestartNote.Text = "Could not save this setting.";
        }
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
        var dialog = new ContentDialog
        {
            XamlRoot = Root.XamlRoot,
            Title = "Cancel active transfers?",
            Content = "Closing stops every running transfer. Partially received files are removed, and open invitations stop working.",
            PrimaryButtonText = "Cancel transfers and close",
            CloseButtonText = "Keep open",
            DefaultButton = ContentDialogButton.Close,
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary)
        {
            _closeConfirmed = true;
            AppWindow.Hide(); // hub disposal waits briefly for cleanup; don't look frozen
            Close();
        }
    }
}
