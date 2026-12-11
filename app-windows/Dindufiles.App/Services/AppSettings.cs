using System.Text.Json;
using System.Text.Json.Serialization;

namespace Dindufiles.App.Services;

/// <summary>
/// User preferences, stored as JSON next to the device identity
/// (%APPDATA%\Dindufiles\settings.json). A missing or unreadable file means defaults.
/// </summary>
public sealed class AppSettings
{
    /// <summary>Combined upload limit for all sends, bytes per second (0 = unlimited).</summary>
    public ulong UploadLimitBytesPerSecond { get; set; }

    /// <summary>Combined download limit for all receives, bytes per second (0 = unlimited).</summary>
    public ulong DownloadLimitBytesPerSecond { get; set; }

    /// <summary>
    /// Use public relay servers so PCs on different networks can connect (NAT traversal,
    /// relayed fallback). Off: direct connections only, no third-party servers.
    /// Applied at startup.
    /// </summary>
    public bool UseRelays { get; set; } = true;

    /// <summary>
    /// List other PCs on the local network and let them ask to send to this one. While on,
    /// this PC announces its Windows name and device ID to the network.
    /// </summary>
    public bool LanDiscovery { get; set; }

    /// <summary>
    /// Look on GitHub for a newer release (at most once a day) and say so in the window.
    /// Contacts github.com with the app version in the User-Agent; nothing is downloaded.
    /// </summary>
    public bool UpdateChecks { get; set; } = true;

    /// <summary>When the last successful update check ran; one check per day.</summary>
    public DateTimeOffset? LastUpdateCheck { get; set; }

    /// <summary>The newest version the user already dismissed a notice for.</summary>
    public string? DismissedUpdate { get; set; }

    // Same base as the core's identity path (crates/dindu-core identity::default_path),
    // which reads %APPDATA%; GetFolderPath would ignore an overridden APPDATA.
    private static string FilePath => Path.Combine(
        Environment.GetEnvironmentVariable("APPDATA") is { Length: > 0 } appData
            ? appData
            : Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
        "Dindufiles", "settings.json");

    public static AppSettings Load()
    {
        try
        {
            using var f = File.OpenRead(FilePath);
            return JsonSerializer.Deserialize(f, SettingsJson.Default.AppSettings) ?? new();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException)
        {
            return new();
        }
    }

    /// <summary>Writes atomically (temp file + replace), so a crash never leaves a torn file.</summary>
    /// <exception cref="IOException">The settings could not be written.</exception>
    public void Save()
    {
        string path = FilePath;
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        string tmp = path + ".tmp";
        File.WriteAllText(tmp, JsonSerializer.Serialize(this, SettingsJson.Default.AppSettings));
        File.Move(tmp, path, overwrite: true);
    }
}

/// <summary>Reflection-free JSON (the release build is trimmed).</summary>
[JsonSourceGenerationOptions(WriteIndented = true)]
[JsonSerializable(typeof(AppSettings))]
internal sealed partial class SettingsJson : JsonSerializerContext;
