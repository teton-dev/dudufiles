using Dindufiles.App.Services;
using Dindufiles.Interop;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace Dindufiles.App.Views;

/// <summary>One row of the offer list.</summary>
public sealed record OfferRow(string Path, string SizeText);

/// <summary>Connect with an invitation, review the offer, and save the files.</summary>
public sealed partial class ReceiveView : UserControl
{
    private TransferHub? _hub;
    private ulong? _op;
    private string _dest = WindowsShell.DownloadsFolder();

    public ReceiveView()
    {
        InitializeComponent();
        DestBox.Text = _dest;
    }

    public void Attach(TransferHub hub) => _hub = hub;

    private void OnTicketChanged(object sender, TextChangedEventArgs e) =>
        ConnectButton.IsEnabled = _op is null && TicketInput.Text.Trim().StartsWith("dindu1", StringComparison.OrdinalIgnoreCase);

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
        if (_hub is null) return;
        var conflict = Enum.Parse<ConflictPolicy>((string)((ComboBoxItem)ConflictBox.SelectedItem).Tag);
        ErrorBar.IsOpen = false;
        try
        {
            _op = _hub.StartReceive(TicketInput.Text, _dest, conflict, new OperationObserver(OnEvent, Progress.Update));
        }
        catch (DinduException ex)
        {
            ShowError(ex.Message);
            return;
        }
        ConnectPanel.Visibility = Visibility.Collapsed;
        Progress.Begin("Connecting to the sender…");
        Progress.Visibility = Visibility.Visible;
    }

    private void OnEvent(DinduEvent ev)
    {
        switch (ev.Kind)
        {
            case "offer":
                ShowOffer(ev);
                break;
            case "completed":
                Finish(ev.Skipped > 0
                    ? $"Saved {ev.Files} file(s). {ev.Skipped} skipped because they already existed."
                    : $"Saved {ev.Files} file(s).", true, ev.Bytes, ev.Files);
                break;
            case "declined":
                Finish("You declined the transfer. Nothing was saved.", false);
                break;
            case "cancelled":
                Finish("Cancelled. Unfinished files were removed; files that had already completed were kept.", false);
                break;
            case "failed":
                Finish("Transfer failed. Unfinished files were removed; files that had already completed were kept.", false);
                ShowError(ev.Error ?? "Unknown error");
                break;
        }
    }

    private void ShowOffer(DinduEvent ev)
    {
        string sender = Format.ShortId(ev.Sender ?? "");
        OfferFrom.Text = $"From device {sender} · {ev.Path}";
        OfferSize.Text = $"{ev.Files} file(s), {Format.Bytes(ev.TotalBytes ?? 0)} total";
        OfferList.ItemsSource = (ev.Entries ?? [])
            .Select(x => new OfferRow(x.Dir ? x.Path + "\\" : x.Path, x.Dir ? "" : Format.Bytes(x.Size)))
            .ToList();
        OfferMore.Text = $"…and {ev.More} more";
        OfferMore.Visibility = ev.More > 0 ? Visibility.Visible : Visibility.Collapsed;
        OfferCard.Visibility = Visibility.Visible;
        Progress.SetState("Review the offer below");
        Progress.SetConnection(ev.Path ?? "direct");
    }

    private void Respond(bool accept)
    {
        if (_op is not { } op || _hub is null) return;
        OfferCard.Visibility = Visibility.Collapsed;
        if (_hub.Respond(op, accept) && accept) Progress.SetState("Receiving…");
    }

    private void OnAccept(object sender, RoutedEventArgs e) => Respond(true);

    private void OnDecline(object sender, RoutedEventArgs e) => Respond(false);

    private void OnCancel(object? sender, EventArgs e)
    {
        if (_op is { } op) _hub?.Cancel(op);
    }

    private void Finish(string state, bool success, ulong? bytes = null, ulong? files = null)
    {
        _op = null;
        OfferCard.Visibility = Visibility.Collapsed;
        Progress.Finish(state, success, bytes, files);
        OpenFolderButton.Visibility = success ? Visibility.Visible : Visibility.Collapsed;
        DonePanel.Visibility = Visibility.Visible;
    }

    private void OnOpenFolder(object sender, RoutedEventArgs e) => WindowsShell.OpenFolder(_dest);

    private void OnNewTransfer(object sender, RoutedEventArgs e)
    {
        TicketInput.Text = "";
        Progress.Visibility = Visibility.Collapsed;
        DonePanel.Visibility = Visibility.Collapsed;
        ErrorBar.IsOpen = false;
        ConnectPanel.Visibility = Visibility.Visible;
    }

    private void ShowError(string message)
    {
        ErrorBar.Title = "Could not receive";
        ErrorBar.Message = message;
        ErrorBar.IsOpen = true;
    }
}
