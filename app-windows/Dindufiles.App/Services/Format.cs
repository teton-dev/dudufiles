namespace Dindufiles.App.Services;

/// <summary>User-facing number formatting (binary units, as Explorer shows them).</summary>
public static class Format
{
    private static readonly string[] Units = ["B", "KB", "MB", "GB", "TB", "PB"];

    public static string Bytes(double n)
    {
        int i = 0;
        while (n >= 1024 && i < Units.Length - 1)
        {
            n /= 1024;
            i++;
        }
        return i == 0 ? $"{n:0} B" : $"{n:0.0} {Units[i]}";
    }

    public static string Speed(double bytesPerSecond) => $"{Bytes(bytesPerSecond)}/s";

    public static string Duration(TimeSpan t) =>
        t.TotalHours >= 1 ? $"{(int)t.TotalHours} h {t.Minutes} min"
        : t.TotalMinutes >= 1 ? $"{t.Minutes} min {t.Seconds} s"
        : $"{Math.Max(1, (int)Math.Ceiling(t.TotalSeconds))} s";

    public static string ShortId(string id) => id.Length > 10 ? id[..10] : id;
}
