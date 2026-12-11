using System.Net;
using System.Text;
using Dindufiles.App.Services;

namespace Dindufiles.Interop.Tests;

public sealed class UpdateNoticeTests
{
    private const string Sample = "version: 0.1.4\r\n\r\n### New\r\n- Update notices.\r\n\r\n### Fixed\r\n- A save folder error names the folder.\r\n";

    [Fact]
    public void ParseReadsTheVersionAndStripsHeadingMarks()
    {
        var w = WhatsNew.Parse("﻿" + Sample);
        Assert.Equal(new Version(0, 1, 4), w.Version);
        Assert.Equal("New\n- Update notices.\n\nFixed\n- A save folder error names the folder.", w.Notes);
    }

    [Theory]
    [InlineData("")]
    [InlineData("0.1.4\n- no key")]
    [InlineData("version: 1.2\n- two parts")]
    [InlineData("version: 1.2.3.4\n- four parts")]
    [InlineData("version: latest\n- not a number")]
    [InlineData("version: -1.2.3\n- negative")]
    public void ParseRejectsAnythingButThreePartVersions(string text) =>
        Assert.Throws<FormatException>(() => WhatsNew.Parse(text));

    [Fact]
    public void VersionsCompareNumericallyNotAsText()
    {
        var latest = new WhatsNew(new Version(0, 1, 10), "");
        Assert.True(latest.IsNewerThan(new Version(0, 1, 9)));
        Assert.False(latest.IsNewerThan(new Version(0, 1, 10)));
        Assert.False(latest.IsNewerThan(new Version(0, 2, 0)));
    }

    [Fact]
    public void SummaryKeepsWholeLinesAndMarksWhatIsLeftOut()
    {
        var w = WhatsNew.Parse("version: 1.0.0\nNew\n- first thing\n- second thing\n- third thing");
        Assert.Equal(w.Notes.Replace("\n\n", "\n"), w.Summary(500));
        Assert.Equal("New\n- first thing…", w.Summary(20));
        Assert.Equal("New…", w.Summary(8));
    }

    [Fact]
    public void SummaryCutsALineLongerThanTheLimit()
    {
        var w = WhatsNew.Parse("version: 1.0.0\n" + new string('x', 100));
        string summary = w.Summary(10);
        Assert.Equal(new string('x', 9) + "…", summary);
    }

    [Fact]
    public async Task ReadRefusesAFileLargerThanTheLimit()
    {
        var big = new MemoryStream(Encoding.UTF8.GetBytes("version: 1.0.0\n" + new string('x', WhatsNew.MaxFileBytes)));
        await Assert.ThrowsAsync<InvalidDataException>(() => WhatsNew.ReadAsync(big, default));
    }

    [Fact]
    public async Task FetchReadsTheFileAndIdentifiesOnlyTheApp()
    {
        using var server = LocalServer.Start(_ => (200, Sample));
        var w = await UpdateChecker.FetchLatestAsync("Dudufiles", "0.1.3", server.Url, default);
        Assert.Equal(new Version(0, 1, 4), w.Version);
        Assert.Equal("Dudufiles/0.1.3", server.LastUserAgent);
    }

    [Fact]
    public async Task FetchReportsAMissingFileAsAnHttpError()
    {
        using var server = LocalServer.Start(_ => (404, "Not Found"));
        await Assert.ThrowsAsync<HttpRequestException>(
            () => UpdateChecker.FetchLatestAsync("Dudufiles", "0.1.3", server.Url, default));
    }

    [Fact]
    public async Task FetchRejectsGarbageFromTheServer()
    {
        using var server = LocalServer.Start(_ => (200, "<html>captive portal</html>"));
        await Assert.ThrowsAsync<FormatException>(
            () => UpdateChecker.FetchLatestAsync("Dudufiles", "0.1.3", server.Url, default));
    }

    /// <summary>One-route HTTP server on a free loopback port, for the fetch tests.</summary>
    private sealed class LocalServer : IDisposable
    {
        private readonly HttpListener _listener = new();
        public Uri Url { get; }
        public string? LastUserAgent { get; private set; }

        private LocalServer(Uri url) => Url = url;

        public static LocalServer Start(Func<HttpListenerRequest, (int Status, string Body)> respond)
        {
            // Probe for a free port: HttpListener cannot bind port 0.
            for (int port = 47900; ; port++)
            {
                var server = new LocalServer(new Uri($"http://127.0.0.1:{port}/whatsnew.txt"));
                server._listener.Prefixes.Add($"http://127.0.0.1:{port}/");
                try { server._listener.Start(); }
                catch (HttpListenerException) when (port < 47999) { continue; }
                _ = server.ServeAsync(respond);
                return server;
            }
        }

        private async Task ServeAsync(Func<HttpListenerRequest, (int Status, string Body)> respond)
        {
            try
            {
                while (true)
                {
                    var ctx = await _listener.GetContextAsync();
                    LastUserAgent = ctx.Request.UserAgent;
                    var (status, body) = respond(ctx.Request);
                    byte[] bytes = Encoding.UTF8.GetBytes(body);
                    ctx.Response.StatusCode = status;
                    await ctx.Response.OutputStream.WriteAsync(bytes);
                    ctx.Response.Close();
                }
            }
            catch (Exception e) when (e is HttpListenerException or ObjectDisposedException)
            {
                // The test ended and disposed the listener.
            }
        }

        public void Dispose() => _listener.Close();
    }
}
