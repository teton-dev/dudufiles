using Dindufiles.App.Services;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.ApplicationModel.DataTransfer;
using Windows.Graphics;

namespace Dindufiles.App;

public sealed partial class MainWindow : Window
{
    private readonly TransferHub _hub;
    private bool _closeConfirmed;

    public MainWindow(TransferHub hub)
    {
        _hub = hub;
        InitializeComponent();
        Title = $"{AppInfo.DisplayName} {AppInfo.Version}";
        TitleText.Text = AppInfo.DisplayName;
        DeviceText.Text = Format.ShortId(hub.DeviceId);
        SendPage.Attach(hub);
        ReceivePage.Attach(hub);
        AppWindow.Resize(new SizeInt32(900, 760));
        AppWindow.SetIcon(Path.Combine(AppContext.BaseDirectory, "Assets", "AppIcon.ico"));
        AppWindow.Closing += OnClosing;
        Closed += (_, _) => _hub.Dispose();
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
            Title = "Cancel the active transfer?",
            Content = "Closing stops the transfer. Partially received files are removed, and an open invitation stops working.",
            PrimaryButtonText = "Cancel transfer and close",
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
