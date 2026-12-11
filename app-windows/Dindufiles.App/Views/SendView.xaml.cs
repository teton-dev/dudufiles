using System.Collections.ObjectModel;
using Dindufiles.App.Controls;
using Dindufiles.App.Services;
using Dindufiles.Interop;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.ApplicationModel.DataTransfer;

namespace Dindufiles.App.Views;

/// <summary>Pick files and create an invitation; the transfer continues in its own card.</summary>
public sealed partial class SendView : UserControl
{
    private readonly ObservableCollection<string> _selection = [];
    private TransferHub? _hub;
    private Action<TransferCard>? _show;

    public SendView()
    {
        InitializeComponent();
        SelectionList.ItemsSource = _selection;
        _selection.CollectionChanged += (_, _) => CreateButton.IsEnabled = _selection.Count > 0;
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
        ErrorBar.IsOpen = false;
        try
        {
            _show(TransferCard.StartSend(_hub, _selection.ToList(), minutes));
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
