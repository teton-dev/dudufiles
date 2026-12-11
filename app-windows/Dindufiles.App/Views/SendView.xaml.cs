using System.Collections.ObjectModel;
using Dindufiles.App.Controls;
using Dindufiles.App.Services;
using Dindufiles.Interop;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.ApplicationModel.DataTransfer;

namespace Dindufiles.App.Views;

/// <summary>One nearby PC in the list.</summary>
public sealed record NearbyRow(NearbyPeer Peer, string ShortId)
{
    public string Name => Peer.Name;
    public string ButtonName => $"Send to {Peer.Name} ({ShortId})";

    /// <summary>Screen readers read this as the list item's name.</summary>
    public override string ToString() => $"{Peer.Name} ({ShortId})";
}

/// <summary>
/// Pick files, then create an invitation or choose a nearby PC; the transfer continues
/// in its own card.
/// </summary>
public sealed partial class SendView : UserControl
{
    private readonly ObservableCollection<string> _selection = [];
    private TransferHub? _hub;
    private Action<TransferCard>? _show;
    private NearbyPeer[] _peers = [];
    private string? _nearbyFailure;

    public SendView()
    {
        InitializeComponent();
        SelectionList.ItemsSource = _selection;
        _selection.CollectionChanged += (_, _) =>
        {
            CreateButton.IsEnabled = NearbyList.IsEnabled = _selection.Count > 0;
            UpdateNearbyHint();
        };
    }

    public void SetNearbyVisible(bool visible)
    {
        NearbyPanel.Visibility = visible ? Visibility.Visible : Visibility.Collapsed;
        _nearbyFailure = null;
        UpdateNearbyHint();
    }

    /// <summary>Replaces the hint, so an empty list is not mistaken for still looking.</summary>
    public void SetNearbyFailure(string failure)
    {
        _nearbyFailure = failure;
        UpdateNearbyHint();
    }

    public void SetNearbyPeers(NearbyPeer[] peers)
    {
        // Rebuilding an unchanged list would steal focus every second.
        if (peers.SequenceEqual(_peers)) return;
        _peers = peers;
        NearbyList.ItemsSource = peers.Select(p => new NearbyRow(p, Format.ShortId(p.Id))).ToList();
        UpdateNearbyHint();
    }

    private void UpdateNearbyHint() =>
        NearbyHint.Text = _nearbyFailure ?? (_peers.Length == 0
            ? $"Looking for PCs… Turn on Nearby PCs in {AppInfo.DisplayName} on the other PC, and allow " +
              $"{AppInfo.DisplayName} through Windows Firewall on both."
            : _selection.Count == 0
                ? "Add files or folders above, then press Send next to a PC."
                : "Press Send next to the PC that should get these.");

    private void OnSendToPeer(object sender, RoutedEventArgs e)
    {
        if (_hub is null || sender is not Button { Tag: NearbyRow row } || _selection.Count == 0) return;
        Start(hub => TransferCard.StartSendToPeer(hub, _selection.ToList(), row.Peer));
    }

    /// <param name="show">Adds a started transfer's card to the transfer list.</param>
    public void Attach(TransferHub hub, Action<TransferCard> show)
    {
        _hub = hub;
        _show = show;
    }

    private void AddPaths(IEnumerable<string> paths)
    {
        foreach (var p in paths)
            if (!_selection.Contains(p, StringComparer.OrdinalIgnoreCase)) _selection.Add(p);
    }

    private void OnDragOver(object sender, DragEventArgs e)
    {
        if (e.DataView.Contains(StandardDataFormats.StorageItems))
        {
            e.AcceptedOperation = DataPackageOperation.Copy;
            e.DragUIOverride.Caption = "Add to transfer";
        }
    }

    private async void OnDrop(object sender, DragEventArgs e)
    {
        if (!e.DataView.Contains(StandardDataFormats.StorageItems)) return;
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
        if (sender is Button { Tag: string path }) _selection.Remove(path);
    }

    private void OnCreateInvitation(object sender, RoutedEventArgs e)
    {
        if (_hub is null || _show is null || _selection.Count == 0) return;
        uint minutes = uint.Parse((string)((ComboBoxItem)ExpiryBox.SelectedItem).Tag);
        Start(hub => TransferCard.StartSend(hub, _selection.ToList(), minutes));
    }

    private void Start(Func<TransferHub, TransferCard> start)
    {
        if (_hub is null || _show is null) return;
        ErrorBar.IsOpen = false;
        try
        {
            _show(start(_hub));
        }
        catch (DinduException ex)
        {
            ErrorBar.Title = "Could not send";
            ErrorBar.Message = ex.Message;
            ErrorBar.IsOpen = true;
            return;
        }
        _selection.Clear(); // ready for the next invitation
    }
}
