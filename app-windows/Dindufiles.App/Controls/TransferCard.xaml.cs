using Dindufiles.App.Services;
using Dindufiles.Interop;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.ApplicationModel.DataTransfer;

namespace Dindufiles.App.Controls;

/// <summary>One row of an offer list.</summary>
public sealed record OfferRow(string Path, string SizeText);

/// <summary>
/// One send or receive operation, from start to its final state. Each card owns
/// its operation ID, destination and UI state, so any number can run side by side.
/// </summary>
public sealed partial class TransferCard : UserControl
{
    private readonly TransferHub _hub;
    private readonly ulong _op;
    private readonly bool _isSend;
    private readonly string? _dest;

    private TransferCard(TransferHub hub, bool isSend, string? dest, Func<OperationObserver, ulong> start)
    {
        InitializeComponent();
        _hub = hub;
        _isSend = isSend;
        _dest = dest;
        DirectionIcon.Glyph = isSend ? "" : "";
        // Throws DinduException before the card is shown if the core refuses.
        _op = start(new OperationObserver(OnEvent, Progress.Update));
    }

    /// <summary>Raised when the user removes a finished card.</summary>
    public event EventHandler? Dismissed;

    /// <exception cref="DinduException">The core refused to start.</exception>
    public static TransferCard StartSend(TransferHub hub, IReadOnlyList<string> paths, uint expiresMinutes)
    {
        var card = new TransferCard(hub, true, null, obs => hub.StartSend(paths, expiresMinutes, obs));
        card.TitleText.Text = paths.Count == 1
            ? $"Sending {System.IO.Path.GetFileName(paths[0].TrimEnd('\\'))}"
            : $"Sending {paths.Count} items";
        card.Progress.Begin("Preparing invitation…");
        return card;
    }

    /// <exception cref="DinduException">The core refused to start.</exception>
    public static TransferCard StartReceive(TransferHub hub, string ticket, string dest, ConflictPolicy conflict)
    {
        var card = new TransferCard(hub, false, dest, obs => hub.StartReceive(ticket, dest, conflict, obs));
        card.TitleText.Text = "Receiving";
        card.Progress.Begin("Connecting to the sender…");
        return card;
    }

    private void OnEvent(DinduEvent ev)
    {
        switch (ev.Kind)
        {
            case "ticket":
                TicketBox.Text = ev.Ticket;
                TitleText.Text = $"{TitleText.Text} · {ev.Files} file(s), {Format.Bytes(ev.TotalBytes ?? 0)}";
                AddressesText.Text = "Reachable at " + string.Join(", ", ev.Addresses ?? [])
                    + (ev.Relay is { } relay
                        ? $" · across the internet via relay {new Uri(relay).Host.TrimEnd('.')}"
                        : " · direct connections only (no relay)")
                    + (ev.Skipped > 0 ? $" · {ev.Skipped} item(s) skipped (links or unsupported names)" : "");
                InvitationPanel.Visibility = Visibility.Visible;
                Progress.SetState("Waiting for the recipient to connect…");
                Progress.SetConnection("Waiting for the recipient");
                break;
            case "connected":
                Progress.SetState($"Recipient {ev.Peer} connected · waiting for them to accept…");
                Progress.SetConnection(ev.Path ?? "direct");
                break;
            case "path_changed":
                Progress.SetConnection(ev.Path ?? "unknown");
                break;
            case "attempt_rejected":
                Progress.SetState($"Rejected a connection attempt ({ev.Reason}) · still waiting…");
                break;
            case "connection_lost":
                // The core restarts progress for the next attempt; restart the view too.
                Progress.Begin("Connection to the recipient was lost · the invitation is still valid, waiting…");
                Progress.SetConnection("Waiting for the recipient");
                break;
            case "offer":
                ShowOffer(ev);
                break;
            case "completed":
                Finish(_isSend
                    ? $"Sent {ev.Files} file(s) to {ev.Peer}."
                    : ev.Skipped > 0
                        ? $"Saved {ev.Files} file(s). {ev.Skipped} skipped because they already existed."
                        : $"Saved {ev.Files} file(s).", true, ev.Bytes, ev.Files);
                break;
            case "declined":
                Finish(_isSend ? "The recipient declined the transfer." : "You declined the transfer. Nothing was saved.", false);
                break;
            case "cancelled":
                Finish(_isSend
                    ? "Cancelled. The invitation can no longer be used."
                    : "Cancelled. Unfinished files were removed; files that had already completed were kept.", false);
                break;
            case "failed":
                Finish(_isSend
                    ? "Transfer failed."
                    : "Transfer failed. Unfinished files were removed; files that had already completed were kept.", false);
                ErrorBar.Title = _isSend ? "Could not send" : "Could not receive";
                ErrorBar.Message = ev.Error ?? "Unknown error";
                ErrorBar.IsOpen = true;
                break;
        }
    }

    private void ShowOffer(DinduEvent ev)
    {
        string sender = Format.ShortId(ev.Sender ?? "");
        TitleText.Text = $"Receiving from {sender}";
        OfferFrom.Text = $"From device {sender} · {ev.Path}";
        OfferSize.Text = $"{ev.Files} file(s), {Format.Bytes(ev.TotalBytes ?? 0)} total";
        OfferList.ItemsSource = (ev.Entries ?? [])
            .Select(x => new OfferRow(x.Dir ? x.Path + "\\" : x.Path, x.Dir ? "" : Format.Bytes(x.Size)))
            .ToList();
        OfferMore.Text = $"…and {ev.More} more";
        OfferMore.Visibility = ev.More > 0 ? Visibility.Visible : Visibility.Collapsed;
        OfferDest.Text = $"Will be saved to {_dest}";
        OfferPanel.Visibility = Visibility.Visible;
        Progress.SetState("Review the offer");
        Progress.SetConnection(ev.Path ?? "direct");
    }

    private void Respond(bool accept)
    {
        OfferPanel.Visibility = Visibility.Collapsed;
        if (_hub.Respond(_op, accept) && accept) Progress.SetState("Receiving…");
    }

    private void OnAccept(object sender, RoutedEventArgs e) => Respond(true);

    private void OnDecline(object sender, RoutedEventArgs e) => Respond(false);

    private void OnCancel(object? sender, EventArgs e) => _hub.Cancel(_op);

    private void Finish(string state, bool success, ulong? bytes = null, ulong? files = null)
    {
        OfferPanel.Visibility = Visibility.Collapsed;
        InvitationPanel.Visibility = Visibility.Collapsed; // a used or dead ticket must not be re-shared
        TicketBox.Text = "";
        Progress.Finish(state, success, bytes, files);
        OpenFolderButton.Visibility = success && !_isSend ? Visibility.Visible : Visibility.Collapsed;
        DismissButton.Visibility = Visibility.Visible;
    }

    private void OnCopyTicket(object sender, RoutedEventArgs e)
    {
        var data = new DataPackage();
        data.SetText(TicketBox.Text);
        Clipboard.SetContent(data);
        CopyText.Text = "Copied";
    }

    private void OnOpenFolder(object sender, RoutedEventArgs e)
    {
        if (_dest is not null) WindowsShell.OpenFolder(_dest);
    }

    private void OnDismiss(object sender, RoutedEventArgs e) => Dismissed?.Invoke(this, EventArgs.Empty);
}
