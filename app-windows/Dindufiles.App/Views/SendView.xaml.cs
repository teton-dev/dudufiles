using System.Collections.ObjectModel;
using Dindufiles.App.Services;
using Dindufiles.Interop;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.ApplicationModel.DataTransfer;

namespace Dindufiles.App.Views;

/// <summary>Pick files, create a one-time invitation, and serve it.</summary>
public sealed partial class SendView : UserControl
{
    private readonly ObservableCollection<string> _selection = [];
    private TransferHub? _hub;
    private ulong? _op;

    public SendView()
    {
        InitializeComponent();
        SelectionList.ItemsSource = _selection;
        _selection.CollectionChanged += (_, _) => CreateButton.IsEnabled = _selection.Count > 0 && _op is null;
    }

    public void Attach(TransferHub hub) => _hub = hub;

    private void AddPaths(IEnumerable<string> paths)
    {
        foreach (var p in paths)
            if (!_selection.Contains(p, StringComparer.OrdinalIgnoreCase)) _selection.Add(p);
    }

    private void OnDragOver(object sender, DragEventArgs e)
    {
        if (_op is null && e.DataView.Contains(StandardDataFormats.StorageItems))
        {
            e.AcceptedOperation = DataPackageOperation.Copy;
            e.DragUIOverride.Caption = "Add to transfer";
        }
    }

    private async void OnDrop(object sender, DragEventArgs e)
    {
        if (_op is not null || !e.DataView.Contains(StandardDataFormats.StorageItems)) return;
        var items = await e.DataView.GetStorageItemsAsync();
        AddPaths(items.Select(i => i.Path).Where(p => !string.IsNullOrEmpty(p)));
    }

    private async void OnAddFiles(object sender, RoutedEventArgs e) => AddPaths(await WindowsShell.PickFilesAsync());

    private async void OnAddFolder(object sender, RoutedEventArgs e)
    {
        if (await WindowsShell.PickFolderAsync() is { } folder) AddPaths([folder]);
    }

    private void OnRemoveItem(object sender, RoutedEventArgs e)
    {
        if (_op is null && sender is Button { Tag: string path }) _selection.Remove(path);
    }

    private void OnCreateInvitation(object sender, RoutedEventArgs e)
    {
        if (_hub is null || _selection.Count == 0) return;
        uint minutes = uint.Parse((string)((ComboBoxItem)ExpiryBox.SelectedItem).Tag);
        ErrorBar.IsOpen = false;
        try
        {
            _op = _hub.StartSend(_selection.ToList(), minutes, new OperationObserver(OnEvent, Progress.Update));
        }
        catch (DinduException ex)
        {
            ShowError(ex.Message);
            return;
        }
        SetBusy(true);
        Progress.Begin("Preparing invitation…");
        Progress.Visibility = Visibility.Visible;
    }

    private void OnEvent(DinduEvent ev)
    {
        switch (ev.Kind)
        {
            case "ticket":
                TicketBox.Text = ev.Ticket;
                OfferSummaryText.Text = $"{ev.Files} file(s), {Format.Bytes(ev.TotalBytes ?? 0)}"
                    + (ev.Skipped > 0 ? $" · {ev.Skipped} item(s) skipped (links or unsupported names)" : "");
                AddressesText.Text = "Reachable at " + string.Join(", ", ev.Addresses ?? []);
                InvitationCard.Visibility = Visibility.Visible;
                Progress.SetState("Waiting for the recipient to connect…");
                Progress.SetConnection("Waiting for the recipient");
                break;
            case "connected":
                Progress.SetState($"Recipient {ev.Peer} connected · waiting for them to accept…");
                Progress.SetConnection(ev.Path ?? "direct");
                break;
            case "attempt_rejected":
                Progress.SetState($"Rejected a connection attempt ({ev.Reason}) · still waiting…");
                break;
            case "connection_lost":
                // The core restarts progress for the next attempt; restart the view too.
                Progress.Begin("Connection to the recipient was lost · the invitation is still valid, waiting…");
                Progress.SetConnection("Waiting for the recipient");
                break;
            case "completed":
                Finish($"Sent {ev.Files} file(s) to {ev.Peer}.", true, ev.Bytes, ev.Files);
                break;
            case "declined":
                Finish("The recipient declined the transfer.", false);
                break;
            case "cancelled":
                Finish("Cancelled. The invitation can no longer be used.", false);
                break;
            case "failed":
                Finish("Transfer failed.", false);
                ShowError(ev.Error ?? "Unknown error");
                break;
        }
    }

    private void Finish(string state, bool success, ulong? bytes = null, ulong? files = null)
    {
        _op = null;
        Progress.Finish(state, success, bytes, files);
        InvitationCard.Visibility = Visibility.Collapsed; // a used or dead ticket must not be re-shared
        TicketBox.Text = "";
        NewButton.Visibility = Visibility.Visible;
    }

    private void OnCancel(object? sender, EventArgs e)
    {
        if (_op is { } op) _hub?.Cancel(op);
    }

    private void OnCopyTicket(object sender, RoutedEventArgs e)
    {
        var data = new DataPackage();
        data.SetText(TicketBox.Text);
        Clipboard.SetContent(data);
        CopyText.Text = "Copied";
    }

    private void OnNewTransfer(object sender, RoutedEventArgs e)
    {
        _selection.Clear();
        Progress.Visibility = Visibility.Collapsed;
        NewButton.Visibility = Visibility.Collapsed;
        ErrorBar.IsOpen = false;
        CopyText.Text = "Copy";
        SetBusy(false);
    }

    private void SetBusy(bool busy)
    {
        SelectPanel.Visibility = busy ? Visibility.Collapsed : Visibility.Visible;
        CreateButton.IsEnabled = !busy && _selection.Count > 0;
    }

    private void ShowError(string message)
    {
        ErrorBar.Title = "Could not send";
        ErrorBar.Message = message;
        ErrorBar.IsOpen = true;
    }
}
