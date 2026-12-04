// Simulated Limbus mod: pushes the same event shapes the BepInEx hooks push, through the real
// DmcClient transport. Usage: ClientHarness [port]
using System;
using System.Collections.Generic;
using System.Threading;
using DmcBridge;

var port = args.Length > 0 ? int.Parse(args[0]) : DmcClient.DefaultPort;
using var client = new DmcClient("127.0.0.1", port) { Log = s => Console.WriteLine("[dmc] " + s) };

client.Push("limbus.story.start", new Dictionary<string, object?> { ["story_id"] = "demo_story", ["lines"] = 3 });
for (var i = 1; i <= 3; i++)
{
    client.PushStoryLine("demo_story", i, "但丁", $"第 {i} 句");
    Thread.Sleep(150);
}
client.Push("limbus.battle.voice", new Dictionary<string, object?> { ["voice"] = "ClashWin", ["special"] = false });
client.Push("limbus.battle.clash", new Dictionary<string, object?> { ["result"] = "win", ["speaker"] = "以实玛利" });
client.Push("limbus.battle.clash_typo");

var flushed = client.Flush(TimeSpan.FromSeconds(5));
Console.WriteLine($"flushed={flushed} sent={client.Sent} dropped={client.Dropped}");
return flushed && client.Dropped == 0 ? 0 : 1;
