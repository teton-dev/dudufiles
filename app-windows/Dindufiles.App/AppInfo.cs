using System.Reflection;

namespace Dindufiles.App;

/// <summary>
/// User-visible branding. The value comes from the <c>BrandName</c> MSBuild property
/// (Dindufiles.App.csproj): development builds say "Dindufiles"; public releases are built
/// with BrandName=Dudufiles (see PLAN.md naming rule). Never hard-code the name elsewhere.
/// </summary>
public static class AppInfo
{
    public static string DisplayName { get; } =
        typeof(AppInfo).Assembly.GetCustomAttributes<AssemblyMetadataAttribute>()
            .FirstOrDefault(a => a.Key == "DisplayName")?.Value
        ?? "Dindufiles";

    public static string Version { get; } =
        typeof(AppInfo).Assembly.GetCustomAttribute<AssemblyInformationalVersionAttribute>()?.InformationalVersion
            .Split('+')[0]
        ?? "0.0.0";
}
