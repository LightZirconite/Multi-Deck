using System.Text;

namespace MultiDeck;

/// <summary>
/// Plain-text local log, rotated daily. Nothing ever leaves the machine.
/// Writing is best-effort by design: a failing log must never take the agent
/// down, because the agent holds system-wide cursor state.
/// </summary>
internal static class Log
{
    private static readonly object Gate = new();
    private static string _dir = "";
    private static string _currentPath = "";
    private static DateOnly _currentDay;
    private static int _retentionDays = 7;

    public static LogLevel Level { get; set; } = LogLevel.Info;
    public static string Directory => _dir;
    public static string CurrentFile => _currentPath;

    public static void Init(string directory, int retentionDays)
    {
        lock (Gate)
        {
            _dir = directory;
            _retentionDays = Math.Max(1, retentionDays);
            System.IO.Directory.CreateDirectory(_dir);
            Roll(DateOnly.FromDateTime(DateTime.Now));
            Purge();
        }
    }

    public static void Debug(string message) => Write(LogLevel.Debug, message);
    public static void Info(string message) => Write(LogLevel.Info, message);
    public static void Warn(string message) => Write(LogLevel.Warn, message);
    public static void Error(string message) => Write(LogLevel.Error, message);

    public static void Error(string message, Exception ex) =>
        Write(LogLevel.Error, message + Environment.NewLine + ex);

    private static void Write(LogLevel level, string message)
    {
        if (level < Level) return;
        try
        {
            lock (Gate)
            {
                if (_dir.Length == 0) return;
                var now = DateTime.Now;
                var day = DateOnly.FromDateTime(now);
                if (day != _currentDay) { Roll(day); Purge(); }

                var line = new StringBuilder(message.Length + 32)
                    .Append(now.ToString("HH:mm:ss.fff"))
                    .Append(level switch
                    {
                        LogLevel.Debug => "  DEBUG  ",
                        LogLevel.Info => "  INFO   ",
                        LogLevel.Warn => "  WARN   ",
                        _ => "  ERROR  ",
                    })
                    .Append(message)
                    .Append(Environment.NewLine);

                File.AppendAllText(_currentPath, line.ToString(), Encoding.UTF8);
            }
        }
        catch
        {
            // An unavailable log must not interrupt the agent.
        }
    }

    private static void Roll(DateOnly day)
    {
        _currentDay = day;
        _currentPath = Path.Combine(_dir, $"multideck-{day:yyyy-MM-dd}.log");
        if (!File.Exists(_currentPath))
        {
            File.WriteAllText(_currentPath,
                $"=== Multi-Deck log — {day:yyyy-MM-dd} ==={Environment.NewLine}",
                Encoding.UTF8);
        }
    }

    private static void Purge()
    {
        try
        {
            var limit = DateTime.Now.AddDays(-_retentionDays);
            foreach (var f in System.IO.Directory.EnumerateFiles(_dir, "multideck-*.log"))
            {
                if (File.GetLastWriteTime(f) < limit) File.Delete(f);
            }
        }
        catch { /* best effort */ }
    }
}

internal enum LogLevel
{
    Debug = 0,
    Info = 1,
    Warn = 2,
    Error = 3,
}
