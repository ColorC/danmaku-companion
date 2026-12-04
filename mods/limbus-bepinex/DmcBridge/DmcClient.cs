// Fire-and-forget JSON-lines client for `dmc live --ingress`.
// Pure .NET (no game / BepInEx references) so it can be compiled and tested outside the game.
//
// Push() never blocks the game thread: it serializes and enqueues; a background thread connects
// to 127.0.0.1:<port> (retrying every 2 s) and writes one JSON object per line. Events that wait
// longer than MaxAgeMs while dmc is unreachable are dropped instead of replayed late.

using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Diagnostics;
using System.Net.Sockets;
using System.Text;
using System.Text.Json;
using System.Threading;

namespace DmcBridge;

public sealed class DmcClient : IDisposable
{
    public const int DefaultPort = 47811;
    public const int MaxAgeMs = 3000;

    private readonly string _host;
    private readonly int _port;
    private readonly string _game;
    private readonly string _source;
    private readonly BlockingCollection<(long ts, string line)> _queue = new(2048);
    private readonly Thread _thread;
    private volatile bool _stop;

    private long _sent;
    private long _dropped;
    public long Sent => Interlocked.Read(ref _sent);
    public long Dropped => Interlocked.Read(ref _dropped);
    public Action<string>? Log { get; set; }

    public DmcClient(string host = "127.0.0.1", int port = DefaultPort, string game = "limbus", string source = "limbus_mod")
    {
        _host = host;
        _port = port;
        _game = game;
        _source = source;
        _thread = new Thread(Run) { IsBackground = true, Name = "dmc-bridge" };
        _thread.Start();
    }

    /// <summary>Queue one event. Field values: string / bool / int / long / double / null / arrays of those.</summary>
    public void Push(string kind, IDictionary<string, object?>? fields = null)
    {
        var f = fields is null ? new Dictionary<string, object?>() : new Dictionary<string, object?>(fields);
        f["capture_unix_ms"] = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        var ev = new Dictionary<string, object?>
        {
            ["source"] = _source,
            ["game"] = _game,
            ["kind"] = kind,
            ["fields"] = f,
        };
        string line;
        try
        {
            line = JsonSerializer.Serialize(ev);
        }
        catch (Exception e)
        {
            Log?.Invoke($"serialize failed for {kind}: {e.Message}");
            Interlocked.Increment(ref _dropped);
            return;
        }
        Interlocked.Increment(ref _pending);
        if (!_queue.TryAdd((Stopwatch.GetTimestamp(), line)))
        {
            Interlocked.Decrement(ref _pending);
            Interlocked.Increment(ref _dropped);
        }
    }

    /// <summary>Exact story anchor: drives fixed danmaku / voice tracks without OCR.</summary>
    public void PushStoryLine(string storyId, int lineIndex, string? speaker = null, string? text = null, bool replay = false)
    {
        var f = new Dictionary<string, object?> { ["story_id"] = storyId, ["line_index"] = lineIndex };
        if (speaker != null) f["speaker"] = speaker;
        if (text != null) f["text"] = text;
        if (replay) f["replay"] = true;
        Push("story_line", f);
    }

    /// <summary>Wait until everything queued so far was written (or the timeout passes).</summary>
    public bool Flush(TimeSpan timeout)
    {
        var sw = Stopwatch.StartNew();
        while (Volatile.Read(ref _pending) != 0)
        {
            if (sw.Elapsed > timeout) return false;
            Thread.Sleep(10);
        }
        return true;
    }

    private int _pending;

    private void Run()
    {
        TcpClient? client = null;
        NetworkStream? stream = null;
        while (!_stop)
        {
            if (!_queue.TryTake(out var item, 200)) continue;
            try
            {
                var ageMs = (Stopwatch.GetTimestamp() - item.ts) * 1000 / Stopwatch.Frequency;
                if (ageMs > MaxAgeMs)
                {
                    Interlocked.Increment(ref _dropped);
                    continue;
                }
                if (stream is null)
                {
                    try
                    {
                        client = new TcpClient { NoDelay = true };
                        client.Connect(_host, _port);
                        stream = client.GetStream();
                        Log?.Invoke($"connected to dmc at {_host}:{_port}");
                    }
                    catch (Exception e)
                    {
                        client?.Dispose();
                        client = null;
                        Interlocked.Increment(ref _dropped);
                        Log?.Invoke($"dmc not reachable ({e.Message}); retrying in 2 s");
                        for (var i = 0; i < 20 && !_stop; i++) Thread.Sleep(100);
                        continue;
                    }
                }
                try
                {
                    var bytes = Encoding.UTF8.GetBytes(item.line + "\n");
                    stream.Write(bytes, 0, bytes.Length);
                    Interlocked.Increment(ref _sent);
                }
                catch (Exception e)
                {
                    Log?.Invoke($"dmc connection lost ({e.Message})");
                    Interlocked.Increment(ref _dropped);
                    stream.Dispose();
                    client?.Dispose();
                    stream = null;
                    client = null;
                }
            }
            finally
            {
                Interlocked.Decrement(ref _pending);
            }
        }
        stream?.Dispose();
        client?.Dispose();
    }

    public void Dispose()
    {
        _stop = true;
        _thread.Join(1000);
    }
}
