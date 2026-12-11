using System.Text;

namespace Dindufiles.App.Services;

/// <summary>
/// The latest release's patch notes, read from the release's <c>whatsnew.txt</c> asset.
/// The file is plain text: a first line <c>version: MAJOR.MINOR.PATCH</c>, then the notes
/// (Markdown headings are tolerated). It is only ever displayed, never acted on.
/// This file has no UI dependencies so the interop test project compiles it too.
/// </summary>
public sealed record WhatsNew(Version Version, string Notes)
{
    /// <summary>The file is a few lines; anything larger is not ours.</summary>
    public const int MaxFileBytes = 16 * 1024;

    private const string VersionKey = "version:";

    /// <exception cref="FormatException">The text is not a valid whatsnew.txt.</exception>
    public static WhatsNew Parse(string text)
    {
        string[] lines = text.Replace("\r\n", "\n").Split('\n');
        string first = lines[0].TrimStart('﻿').Trim();
        if (!first.StartsWith(VersionKey, StringComparison.OrdinalIgnoreCase))
            throw new FormatException($"whatsnew.txt must start with \"{VersionKey} X.Y.Z\", found \"{Clip(first)}\"");
        string number = first[VersionKey.Length..].Trim();
        // Exactly three numeric parts: System.Version would also accept "1.2" and "1.2.3.4".
        if (!Version.TryParse(number, out var version) || version.Build < 0 || version.Revision >= 0)
            throw new FormatException($"whatsnew.txt version must look like 1.2.3, found \"{Clip(number)}\"");
        var notes = lines.Skip(1).Select(StripHeadingMarks).ToArray();
        return new WhatsNew(version, string.Join('\n', notes).Trim());
    }

    /// <summary>
    /// Reads a whatsnew.txt response, refusing more than <see cref="MaxFileBytes"/> so a wrong
    /// or hostile server cannot make the app buffer an arbitrary amount.
    /// </summary>
    /// <exception cref="InvalidDataException">The response is too large.</exception>
    /// <exception cref="FormatException">The text is not a valid whatsnew.txt.</exception>
    public static async Task<WhatsNew> ReadAsync(Stream body, CancellationToken cancel)
    {
        var buffer = new byte[MaxFileBytes + 1];
        int length = 0, n;
        while (length < buffer.Length && (n = await body.ReadAsync(buffer.AsMemory(length), cancel)) > 0)
            length += n;
        if (length > MaxFileBytes)
            throw new InvalidDataException($"whatsnew.txt is larger than {MaxFileBytes} bytes");
        return Parse(Encoding.UTF8.GetString(buffer, 0, length));
    }

    public bool IsNewerThan(Version installed) => Version > installed;

    /// <summary>
    /// The notes cut to at most <paramref name="maxChars"/> characters plus a closing "…" that
    /// marks anything left out, ending on a whole line where possible.
    /// </summary>
    public string Summary(int maxChars)
    {
        var kept = new StringBuilder();
        foreach (string line in Notes.Split('\n').Where(l => l.Length > 0))
        {
            int extra = (kept.Length > 0 ? 1 : 0) + line.Length;
            if (kept.Length + extra > maxChars)
            {
                // Not even the first line fits: cut it mid-line rather than show nothing.
                if (kept.Length == 0) kept.Append(line.AsSpan(0, Math.Max(0, maxChars - 1)).TrimEnd());
                return kept.Append('…').ToString();
            }
            if (kept.Length > 0) kept.Append('\n');
            kept.Append(line);
        }
        return kept.ToString();
    }

    private static string StripHeadingMarks(string line) => line.TrimStart('#').TrimStart();

    private static string Clip(string s) => s.Length <= 40 ? s : s[..40] + "…";
}
