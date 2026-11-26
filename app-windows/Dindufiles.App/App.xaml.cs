using Dindufiles.App.Services;
using Microsoft.UI.Xaml;

namespace Dindufiles.App;

public partial class App : Application
{
    private MainWindow? _window;

    public App() => InitializeComponent();

    /// <summary>The main window (needed to parent file pickers in an unpackaged app).</summary>
    public static MainWindow MainWindow => ((App)Current)._window ?? throw new InvalidOperationException("window not created");

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        TransferHub hub;
        try
        {
            hub = TransferHub.Create(Microsoft.UI.Dispatching.DispatcherQueue.GetForCurrentThread());
        }
        catch (Exception e)
        {
            NativeDialogs.ShowFatal($"{AppInfo.DisplayName} could not start:\n\n{e.Message}");
            Exit();
            return;
        }
        _window = new MainWindow(hub);
        _window.Activate();
    }
}
