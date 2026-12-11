using System.Net.Http.Headers;

namespace Dindufiles.App.Services;

/// <summary>
/// Looks for a newer release by reading the latest release's <c>whatsnew.txt</c> from GitHub.
/// It only reads and tells the user: nothing is downloaded, installed or run. The request
/// carries no identifier beyond the app version in the User-Agent. This file has no UI
/// dependencies so the interop test project compiles it too.
/// </summary>
public static class UpdateChecker
{
    /// <summary>GitHub redirects "latest" to the newest published release's asset.</summary>
    public static readonly Uri WhatsNewUrl =
        new("https://github.com/teton-dev/dudufiles/releases/latest/download/whatsnew.txt");

    /// <summary>Where the notice sends the user. Fixed in code: the file never supplies a link.</summary>
    public static readonly Uri ReleasesUrl = new("https://github.com/teton-dev/dudufiles/releases/latest");

    private static readonly TimeSpan Timeout = TimeSpan.FromSeconds(10);

    // One client for the process (AGENTS.md §3): HttpClient is meant to be reused.
    private static readonly HttpClient Http = new() { Timeout = Timeout };

    /// <summary>The newest release's notes, whether or not it is newer than this app.</summary>
    /// <exception cref="HttpRequestException">No release is published, or GitHub is unreachable.</exception>
    /// <exception cref="TaskCanceledException">The request timed out or was cancelled.</exception>
    /// <exception cref="InvalidDataException">The response is larger than a whatsnew.txt can be.</exception>
    /// <exception cref="FormatException">The response is not a valid whatsnew.txt.</exception>
    public static async Task<WhatsNew> FetchLatestAsync(string product, string appVersion, Uri url, CancellationToken cancel)
    {
        using var request = new HttpRequestMessage(HttpMethod.Get, url);
        request.Headers.UserAgent.Add(new ProductInfoHeaderValue(product, appVersion));
        using var response = await Http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, cancel);
        response.EnsureSuccessStatusCode();
        await using var body = await response.Content.ReadAsStreamAsync(cancel);
        return await WhatsNew.ReadAsync(body, cancel);
    }
}
