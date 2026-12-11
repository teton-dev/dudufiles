using Dindufiles.App.Controls;
using Dindufiles.App.Services;
using Dindufiles.Interop;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace Dindufiles.App.Views;

/// <summary>Connect with an invitation; the offer and transfer continue in their own card.</summary>
public sealed partial class ReceiveView : UserControl
{
    private TransferHub? _hub;
    private Action<TransferCard>? _show;
    private string _dest = WindowsShell.DownloadsFolder();

    public ReceiveView()
    {
        InitializeComponent();
        DestBox.Text = _dest;
    }

    /// <param name="show">Adds a started transfer's card to the transfer list.</param>
    public void Attach(TransferHub hub, Action<TransferCard> show)
    {
        _hub = hub;
        _show = show;
    }

    /// <summary>The chosen folder and conflict choice, also used for nearby PCs' offers.</summary>
    public string Destination => _dest;

    public ConflictPolicy Conflict =>
        Enum.Parse<ConflictPolicy>((string)((ComboBoxItem)ConflictBox.SelectedItem).Tag);

    private void OnTicketChanged(object sender, TextChangedEventArgs e) =>
        ConnectButton.IsEnabled = TicketInput.Text.Trim().StartsWith("dindu1", StringComparison.OrdinalIgnoreCase);

    private async void OnBrowse(object sender, RoutedEventArgs e)
    {
        if (await WindowsShell.PickFolderAsync() is { } folder)
        {
            _dest = folder;
            DestBox.Text = folder;
        }
    }

    private void OnConnect(object sender, RoutedEventArgs e)
    {
        if (_hub is null || _show is null) return;
        ErrorBar.IsOpen = false;
        try
        {
            // The card captures this destination; changing the folder later does
            // not affect transfers already started.
            _show(TransferCard.StartReceive(_hub, TicketInput.Text, _dest, Conflict));
        }
        catch (DinduException ex)
        {
            ErrorBar.Title = "Could not receive";
            ErrorBar.Message = ex.Message;
            ErrorBar.IsOpen = true;
            return;
        }
        TicketInput.Text = ""; // ready for the next invitation
    }
}
