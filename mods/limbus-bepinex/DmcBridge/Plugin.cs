// BepInEx 6 (IL2CPP) plugin for Limbus Company: pushes story / battle events to `dmc live --ingress`.
//
// Hook targets (class + method + parameter names) are the same ones the open-source
// LocalizeLimbusCompany mod patches (Plugin/ChineseFont.cs, Plugin/LLC/*.cs), so they exist in the
// current game build family. What has NOT been verified on a running game: how often each hook
// fires, and a per-line story hook — that one is left configurable (LineHook) and off by default.
//
// Game types come from BepInEx/interop/Assembly-CSharp.dll, which BepInEx generates on the first
// launch after installation. Build and install: see docs/custom-triggers.md.

using System;
using System.Collections.Generic;
using BepInEx;
using BepInEx.Configuration;
using BepInEx.Unity.IL2CPP;
using HarmonyLib;

namespace DmcBridge;

[BepInPlugin(Guid, Name, Version)]
public sealed class DmcBridgePlugin : BasePlugin
{
    public const string Guid = "danmaku-companion.dmc-bridge";
    public const string Name = "DmcBridge";
    public const string Version = "0.1.0";

    internal static DmcClient? Client;
    internal static string CurrentScenario = "";
    internal static int LineCounter;
    private static int _lineArgIndex = -1;

    public override void Load()
    {
        var host = Config.Bind("dmc", "Host", "127.0.0.1", "dmc live --ingress host (loopback only).");
        var port = Config.Bind("dmc", "Port", DmcClient.DefaultPort, "dmc live --ingress port.");
        var lineHook = Config.Bind("story", "LineHook", "",
            "Optional per-line hook 'Type:Method' (find it with UnityExplorer). Empty = off. " +
            "Each call pushes story_line with the current scenario id.");
        var lineArg = Config.Bind("story", "LineIndexArg", -1,
            "Index of the int argument of LineHook that is the line index. -1 = count calls since scenario start.");

        Client = new DmcClient(host.Value, port.Value) { Log = s => Log.LogInfo("[dmc] " + s) };
        var harmony = new Harmony(Guid);
        harmony.PatchAll(typeof(LimbusHooks));

        if (!string.IsNullOrWhiteSpace(lineHook.Value))
        {
            var target = AccessTools.Method(lineHook.Value);
            if (target is null)
            {
                Log.LogWarning($"[dmc] LineHook '{lineHook.Value}' not found; per-line anchors disabled");
            }
            else
            {
                _lineArgIndex = lineArg.Value;
                harmony.Patch(target, postfix: new HarmonyMethod(typeof(DmcBridgePlugin), nameof(OnLineHook)));
                Log.LogInfo($"[dmc] per-line hook on {lineHook.Value}");
            }
        }
        Log.LogInfo($"[dmc] bridge loaded; pushing to {host.Value}:{port.Value}");
    }

    public override bool Unload()
    {
        Client?.Dispose();
        return true;
    }

    private static void OnLineHook(object[] __args)
    {
        int index;
        if (_lineArgIndex >= 0 && _lineArgIndex < __args.Length && __args[_lineArgIndex] is int i)
            index = i;
        else
            index = LineCounter++;
        Client?.PushStoryLine(CurrentScenario, index);
    }
}

internal static class LimbusHooks
{
    // Story scenario loaded: scenarioID is the story id used by the game's story data
    // (same id our story index is built from).
    [HarmonyPatch(typeof(StoryDataParser), nameof(StoryDataParser.GetScenario))]
    [HarmonyPostfix]
    private static void OnScenario(string scenarioID, Scenario __result)
    {
        DmcBridgePlugin.CurrentScenario = scenarioID ?? "";
        DmcBridgePlugin.LineCounter = 0;
        var lines = __result?.Scenarios?.Count ?? 0;
        DmcBridgePlugin.Client?.Push("limbus.story.start", new Dictionary<string, object?>
        {
            ["story_id"] = scenarioID,
            ["lines"] = lines,
        });
    }

    // A sinner plays a battle voice line (skill use, clash, hit, defeat ...).
    [HarmonyPatch(typeof(BattleUnitView), nameof(BattleUnitView.SetPlayVoice))]
    [HarmonyPostfix]
    private static void OnBattleVoice(BattleCharacterVoiceType key, bool isSpecial)
    {
        DmcBridgePlugin.Client?.Push("limbus.battle.voice", new Dictionary<string, object?>
        {
            ["voice"] = key.ToString(),
            ["special"] = isSpecial,
        });
    }

    // Clash result typography ("parrying typo") shown on screen.
    [HarmonyPatch(typeof(ParryingTypoUI), nameof(ParryingTypoUI.SetParryingTypoData))]
    [HarmonyPostfix]
    private static void OnClashTypo()
    {
        DmcBridgePlugin.Client?.Push("limbus.battle.clash_typo");
    }
}
