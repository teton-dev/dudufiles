using System.Runtime.InteropServices;
using Windows.Storage.Pickers;

namespace Dindufiles.App.Services;

/// <summary>Small Windows shell helpers: known folders, pickers, opening a folder.</summary>
public static partial class WindowsShell
{
    private static readonly Guid DownloadsFolderId = new("374DE290-123F-4565-9164-39C4925E467B");

    [LibraryImport("shell32.dll")]
    private static partial int SHGetKnownFolderPath(in Guid rfid, uint flags, nint token, out nint path);

    /// <summary>The user's Downloads folder, honoring relocation; falls back to %USERPROFILE%\Downloads.</summary>
    public static string DownloadsFolder()
    {
        if (SHGetKnownFolderPath(DownloadsFolderId, 0, 0, out nint p) == 0)
        {
            try { return Marshal.PtrToStringUni(p)!; }
            finally { Marshal.FreeCoTaskMem(p); }
        }
        return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), "Downloads");
    }

    public static async Task<IReadOnlyList<string>> PickFilesAsync()
    {
        var picker = new FileOpenPicker();
        picker.FileTypeFilter.Add("*");
        Parent(picker);
        var files = await picker.PickMultipleFilesAsync();
        return files.Select(f => f.Path).ToList();
    }

    public static async Task<string?> PickFolderAsync()
    {
        var picker = new FolderPicker();
        picker.FileTypeFilter.Add("*");
        Parent(picker);
        return (await picker.PickSingleFolderAsync())?.Path;
    }

    /// <summary>Restores the window if minimized and flashes it until it is looked at.</summary>
    public static void DemandAttention(Microsoft.UI.Xaml.Window window)
    {
        if (window.AppWindow.Presenter is Microsoft.UI.Windowing.OverlappedPresenter
            { State: Microsoft.UI.Windowing.OverlappedPresenterState.Minimized } presenter)
        {
            presenter.Restore();
        }
        window.Activate();
        var info = new FlashInfo
        {
            Size = (uint)Marshal.SizeOf<FlashInfo>(),
            Window = WinRT.Interop.WindowNative.GetWindowHandle(window),
            Flags = FlashAll | FlashUntilForeground,
        };
        FlashWindowEx(ref info);
    }

    private const uint FlashAll = 3;
    private const uint FlashUntilForeground = 12;

    [StructLayout(LayoutKind.Sequential)]
    private struct FlashInfo
    {
        public uint Size;
        public nint Window;
        public uint Flags;
        public uint Count;
        public uint TimeoutMs;
    }

    [LibraryImport("user32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static partial bool FlashWindowEx(ref FlashInfo info);

    [LibraryImport("kernel32.dll")]
    private static partial int GetCurrentPackageFullName(ref uint length, nint name);

    private const int AppModelErrorNoPackage = 15700;

    /// <summary>True in the Microsoft Store (MSIX) build, whose updates come from the Store.</summary>
    public static bool IsPackaged()
    {
        uint length = 0;
        return GetCurrentPackageFullName(ref length, 0) != AppModelErrorNoPackage;
    }

    /// <summary>Opens a folder in Explorer. Never used to open received files themselves.</summary>
    public static void OpenFolder(string path) =>
        System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo("explorer.exe", $"\"{path}\"") { UseShellExecute = false });

    // Unpackaged apps must give WinRT pickers an owner window.
    private static void Parent(object picker) =>
        WinRT.Interop.InitializeWithWindow.Initialize(picker, WinRT.Interop.WindowNative.GetWindowHandle(App.MainWindow));
}

/// <summary>Last-resort message box for failures before any window exists.</summary>
public static partial class NativeDialogs
{
    [LibraryImport("user32.dll", EntryPoint = "MessageBoxW", StringMarshalling = StringMarshalling.Utf16)]
    private static partial int MessageBox(nint hwnd, string text, string caption, uint type);

    public static void ShowFatal(string message) => MessageBox(0, message, AppInfo.DisplayName, 0x10 /* MB_ICONERROR */);
}
