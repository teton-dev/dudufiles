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
