using System.Net.WebSockets;
using System.Diagnostics;
using System.IO;
using System.Text;
using System.Text.Json;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using System.Linq;
using System.Buffers;

namespace RemoteKit.IPhoneMirror;

public sealed class App : Application
{
    [STAThread] public static void Main(string[] args)
    {
        var url = args.FirstOrDefault(a => !a.StartsWith("--", StringComparison.Ordinal));
        var probe = args.Contains("--measure-session");
        if (probe) {
            using var state = JsonDocument.Parse(File.ReadAllText(Path.Combine(Environment.CurrentDirectory, "session.json")));
            url = state.RootElement.GetProperty("url").GetString();
        }
        var window = new MirrorWindow(url, args.Contains("--stop-relay-on-close", StringComparer.Ordinal));
        if (probe) window.Measure();
        new App().Run(window);
    }
}

public sealed class MirrorWindow : Window
{
    readonly Border _screenHost = new() { Background = Brushes.Black, ClipToBounds = true };
    // Fill the viewport and crop only the excess dimension; a letterboxed mirror
    // makes the usable iPhone surface look like black side bars.
    readonly Image _screen = new() { Stretch = Stretch.UniformToFill, StretchDirection = StretchDirection.Both, HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center };
    readonly ClientWebSocket _socket = new();
    readonly OrderedInputSender _inputSender;
    readonly BoundedInputTransport _inputTransport;
    readonly object _frameGate = new();
    readonly string _url;
    readonly bool _stopRelayOnClose;
    sealed record Encoded(byte[] Bytes, int Count, bool Pooled, long Received)
    {
        int _references = 1;
        public void Retain() => Interlocked.Increment(ref _references);
        public void Release() { if (Interlocked.Decrement(ref _references) == 0 && Pooled) ArrayPool<byte>.Shared.Return(Bytes); }
    }
    Encoded? _latestFrame;
    Encoded? _previousFrame;
    int _duplicateFrames;
    int _decodeFailures;
    bool _renderQueued;
    WriteableBitmap? _surface;
    int _decodeWidth = 720;
    long _decodeTicks;
    int _decodeCount;
    record Decoded(int Width, int Height, byte[] Pixels, long Start);
    bool _sizeGuard;
    bool _fitQueued;
    bool _closing;
    bool _pressed;
    (double x, double y) _lastPointer = (0.5, 0.5);
    int _frameWidth = 1179, _frameHeight = 2556;

    public MirrorWindow(string? url, bool stopRelayOnClose)
    {
        _url = url ?? throw new ArgumentException("Relay URL is required");
        _stopRelayOnClose = stopRelayOnClose;
        _inputTransport = new BoundedInputTransport(async (data, cancellation) => {
            if (_socket.State == WebSocketState.Open)
                await _socket.SendAsync(data.AsMemory(), WebSocketMessageType.Text, true, cancellation);
        }, () => _socket.Abort(), TimeSpan.FromSeconds(2));
        _inputSender = new OrderedInputSender(_inputTransport.SendAsync);
        Title = "Mirror iPhone";
        Width = 390; Height = 930; MinWidth = 300; MinHeight = 500;
        Background = Brushes.Black; WindowStartupLocation = WindowStartupLocation.CenterScreen;
        var grid = new Grid();
        grid.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });
        grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        _screenHost.Child = _screen; Grid.SetRow(_screenHost, 0); grid.Children.Add(_screenHost);
        var bar = new DockPanel { LastChildFill = false, Background = new SolidColorBrush(Color.FromRgb(28,28,28)), HorizontalAlignment = HorizontalAlignment.Stretch };
        var volumeDown = Button("Volume −", (_, _) => SendAction("volumeDown"));
        var volumeUp = Button("Volume +", (_, _) => SendAction("volumeUp"));
        var power = Button("Power", (_, _) => SendAction("power"));
        bar.Children.Add(volumeDown); bar.Children.Add(volumeUp); bar.Children.Add(power);
        Grid.SetRow(bar, 1); grid.Children.Add(bar);
        var outer = new DockPanel(); outer.Children.Add(grid); Content = outer;
        _screen.MouseLeftButtonDown += ScreenDown; _screen.MouseMove += ScreenMove; _screen.MouseLeftButtonUp += ScreenUp;
        SizeChanged += (_, _) => {
            _decodeWidth = Math.Clamp((int)Math.Ceiling(ActualWidth * VisualTreeHelper.GetDpi(this).DpiScaleX * 1.2), 540, 1290);
            QueueFitWindow();
        };
        _screen.LostMouseCapture += (_, _) => _ = CancelPointer();
        Deactivated += (_, _) => _ = CancelPointer();
        PreviewKeyDown += (_, e) => { if (e.Key == Key.Escape) _ = CancelPointer(); };
        Loaded += async (_, _) => await Task.Run(RunAsync);
        Closing += OnClosing;
    }
    int _received, _decoded;
    long _lastReceive;
    readonly List<double> _delay = new();
    bool _measure;
    public void Measure()
    {
        _measure = true;
        ShowActivated = false;
        var clock = Stopwatch.StartNew();
        int seen=0, renders=0;
        double first=0, last=0, maxGap=0;
        CompositionTarget.Rendering += (_,_) => {
            if (seen == _decoded) return;
            seen = _decoded;
            double now = clock.Elapsed.TotalMilliseconds;
            if (renders++ == 0) first=now;
            else maxGap=Math.Max(maxGap,now-last);
            last=now;
        };
        var timer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(16) };
        timer.Tick += (_,_) => {
            timer.Stop();
            _delay.Sort();
            File.WriteAllText("viewer-metrics.json",JsonSerializer.Serialize(new {
                received=_received, decoded=_decoded, renders, first, last, maxGap, decodeCount=_decodeCount, avgDecodeMs=_decodeTicks*1000.0/Stopwatch.Frequency/Math.Max(1,_decodeCount),
                compositionFps=(renders-1)*1000/Math.Max(1,last-first),
                receiveToImageP95Ms=_delay.Count>0?_delay[(int)(_delay.Count*.95)]:-1,
                width=_frameWidth,height=_frameHeight, hostW=_screenHost.ActualWidth,hostH=_screenHost.ActualHeight
            }));
            Close();
        };
        timer.Start();
    }
    static Button Button(string text, RoutedEventHandler click) { var b = new Button { Content=text, Margin=new Thickness(3), Padding=new Thickness(8,5,8,5), Foreground=Brushes.White, Background=new SolidColorBrush(Color.FromRgb(55,55,55)) }; b.Click += click; return b; }
    async Task RunAsync()
    {
        byte[]? buffer = ArrayPool<byte>.Shared.Rent(1024 * 1024);
        try {
            var http = new Uri(_url, UriKind.Absolute);
            var builder = new UriBuilder(http) { Scheme = http.Scheme == Uri.UriSchemeHttps ? Uri.UriSchemeWss : Uri.UriSchemeWs };
            builder.Path = http.AbsolutePath.TrimEnd('/') + "/ws";
            builder.Query = http.Query.TrimStart('?');
            var u = builder.Uri;
            await _socket.ConnectAsync(u, CancellationToken.None);
            while (_socket.State == WebSocketState.Open) {
                int length = 0;
                ValueWebSocketReceiveResult r;
                do {
                    if (length == buffer.Length)
                    {
                        // Bound malformed messages; normal USB JPEGs are far smaller.
                        if (buffer.Length >= 32 * 1024 * 1024) throw new IOException("Mirror frame exceeds 32 MiB");
                        var larger = ArrayPool<byte>.Shared.Rent(buffer.Length * 2);
                        buffer.AsSpan(0, length).CopyTo(larger);
                        ArrayPool<byte>.Shared.Return(buffer);
                        buffer = larger;
                    }
                    r = await _socket.ReceiveAsync(buffer.AsMemory(length), CancellationToken.None);
                    if (r.MessageType == WebSocketMessageType.Close) return;
                    length += r.Count;
                } while (!r.EndOfMessage);
                if (r.MessageType == WebSocketMessageType.Text) {
                    try
                    {
                        using var doc = JsonDocument.Parse(buffer.AsMemory(0, length));
                        var root = doc.RootElement;
                        if (root.TryGetProperty("t", out var t) && t.GetString() == "frame")
                        {
                            int w = root.GetProperty("w").GetInt32(), h = root.GetProperty("h").GetInt32();
                            if (w != _frameWidth || h != _frameHeight)
                                _ = Dispatcher.InvokeAsync(() => { _frameWidth=w; _frameHeight=h; QueueFitWindow(); });
                        }
                        else if (root.TryGetProperty("t", out var st) && st.GetString() == "status")
                        {
                        }
                    }
                    catch { }
                } else if (r.MessageType == WebSocketMessageType.Binary) {
                    var frameBuffer = buffer;
                    buffer = null; // ownership transfers even when closing or dropping
                    ShowFrame(new Encoded(frameBuffer, length, true, Stopwatch.GetTimestamp()));
                    buffer = ArrayPool<byte>.Shared.Rent(1024 * 1024);
                }
            }
        } catch(Exception) { }
        finally { if (buffer != null) ArrayPool<byte>.Shared.Return(buffer); }
    }
    void ShowFrame(byte[] bytes)
    {
        ShowFrame(new Encoded(bytes, bytes.Length, false, Stopwatch.GetTimestamp()));
    }
    void ShowFrame(Encoded frame)
    {
        Encoded? old;
        Encoded? previous;
        bool start;
        lock (_frameGate)
        {
            if (_closing) { frame.Release(); return; }
            _lastReceive = frame.Received;
            _received++;
            // USB sends repeated images on static screens. Identical JPEG bytes
            // imply identical decoded pixels; keep the existing pending/surface
            // instead of spending another decode and upload on the same image.
            if (_previousFrame is { } same && same.Count == frame.Count &&
                same.Bytes.AsSpan(0, same.Count).SequenceEqual(frame.Bytes.AsSpan(0, frame.Count)))
            {
                _duplicateFrames++;
                frame.Release();
                return;
            }
            previous = _previousFrame;
            frame.Retain();
            _previousFrame = frame;
            old = _latestFrame;
            _latestFrame = frame;
            start = !_renderQueued;
            if (start) _renderQueued = true;
        }
        previous?.Release();
        old?.Release();
        if (start) _ = Task.Run(DecodeLatest);
    }
    void DecodeLatest()
    {
        while (true)
        {
            Encoded? frame;
            lock (_frameGate)
            {
                frame = _latestFrame;
                _latestFrame = null;
                if (frame == null) { _renderQueued = false; return; }
            }
            try
            {
                long start = Stopwatch.GetTimestamp();
                var framePixels = FrameDecoder.Decode(frame.Bytes, frame.Count, Math.Min(_frameWidth, _decodeWidth));
                int w=framePixels.Width, h=framePixels.Height;
                var pixels=framePixels.Pixels;
                _decodeTicks += Stopwatch.GetTimestamp() - start;
                _decodeCount++;
                var next = new Decoded(w,h,pixels,frame.Received);
                Decoded? old;
                lock (_frameGate)
                {
                    if (_closing) { ArrayPool<byte>.Shared.Return(pixels); return; }
                    old=Interlocked.Exchange(ref _pending,next);
                }
                if (old != null) System.Buffers.ArrayPool<byte>.Shared.Return(old.Pixels);
                if (Interlocked.Exchange(ref _presentQueued, 1) == 0)
                    _ = Dispatcher.InvokeAsync(Present, DispatcherPriority.Background);
            }
            catch (Exception ex) when (ex is IOException or ArgumentException or NotSupportedException or InvalidOperationException or FileFormatException)
            {
                Interlocked.Increment(ref _decodeFailures);
                // Failed bytes must remain eligible for a later decode attempt.
                lock (_frameGate)
                {
                    if (ReferenceEquals(_previousFrame, frame))
                    {
                        _previousFrame = null;
                        frame.Release();
                    }
                }
            }
            finally { frame.Release(); }
        }
    }
    Decoded? _pending;
    int _presentQueued;
    void Present()
    {
        var next = Interlocked.Exchange(ref _pending,null);
        if (next == null) { Interlocked.Exchange(ref _presentQueued, 0); return; }
        try
        {
            int w=next.Width,h=next.Height;
            if (_surface == null || _surface.PixelWidth!=w || _surface.PixelHeight!=h)
            {
                _surface=new WriteableBitmap(w,h,96,96,PixelFormats.Bgr32,null);
                _screen.Source=_surface;
                QueueFitWindow();
            }
            _surface.WritePixels(new Int32Rect(0,0,w,h),next.Pixels,w*4,0);
            _decoded++;
            if (_measure) _delay.Add(Stopwatch.GetElapsedTime(next.Start).TotalMilliseconds);
        }
        finally { System.Buffers.ArrayPool<byte>.Shared.Return(next.Pixels); }
        // Release the one Dispatcher callback permit before re-checking. A decoder
        // racing this check either schedules itself or leaves a pending frame here.
        Interlocked.Exchange(ref _presentQueued, 0);
        if (Volatile.Read(ref _pending) != null && Interlocked.Exchange(ref _presentQueued, 1) == 0)
            _ = Dispatcher.InvokeAsync(Present, DispatcherPriority.Background);
    }
    void QueueFitWindow()
    {
        if (_fitQueued) return;
        _fitQueued = true;
        _ = Dispatcher.BeginInvoke(DispatcherPriority.Loaded, new Action(() => { _fitQueued = false; FitWindowToFrame(); }));
    }
    void FitWindowToFrame()
    {
        if (_sizeGuard || _frameWidth <= 0 || _frameHeight <= 0 || _screenHost.ActualWidth <= 1 || _screenHost.ActualHeight <= 1) return;
        var chromeWidth = Math.Max(0, ActualWidth - _screenHost.ActualWidth);
        var chromeHeight = Math.Max(0, ActualHeight - _screenHost.ActualHeight);
        var targetHeight = _screenHost.ActualWidth * _frameHeight / _frameWidth;
        if (Math.Abs(targetHeight - _screenHost.ActualHeight) < 1) return;
        _sizeGuard = true;
        try { Height = Math.Max(MinHeight, targetHeight + chromeHeight); }
        finally { _sizeGuard = false; }
    }
    async void SendAction(string name) => await Send(new {t="action",name});
    Task Send(object obj, bool coalesceMove = false)
    {
        if (_socket.State != WebSocketState.Open) return Task.CompletedTask;
        var data = Encoding.UTF8.GetBytes(JsonSerializer.Serialize(obj));
        return _inputSender.Enqueue(data, coalesceMove);
    }
    // The image uses UniformToFill, so map input through the same crop rather
    // than the old letterbox geometry.
    (double x,double y) Point(Point p) { var w=_screen.ActualWidth; var h=_screen.ActualHeight; if(w<=0||h<=0)return(0.5,0.5); var scale=Math.Max(w/_frameWidth,h/_frameHeight); var dw=_frameWidth*scale; var dh=_frameHeight*scale; var ox=(w-dw)/2; var oy=(h-dh)/2; return(Math.Clamp((p.X-ox)/dw,0,1),Math.Clamp((p.Y-oy)/dh,0,1)); }
    async void ScreenDown(object s,MouseButtonEventArgs e) { _pressed = true; _screen.CaptureMouse(); var p = _lastPointer = Point(e.GetPosition(_screen)); await Send(new { t = "down", x = p.x, y = p.y }); }
    async void ScreenMove(object s, MouseEventArgs e) { if (!_pressed) return; var p = _lastPointer = Point(e.GetPosition(_screen)); await Send(new { t = "move", x = p.x, y = p.y }, coalesceMove: true); }
    async void ScreenUp(object s, MouseButtonEventArgs e) { if (!_pressed) return; _pressed = false; _screen.ReleaseMouseCapture(); var p = _lastPointer = Point(e.GetPosition(_screen)); await Send(new { t = "up", x = p.x, y = p.y }); }
    async Task CancelPointer()
    {
        if (!_pressed) return;
        _pressed = false;
        if (_screen.IsMouseCaptured) _screen.ReleaseMouseCapture();
        await Send(new { t = "up", x = _lastPointer.x, y = _lastPointer.y });
    }
    async void OnClosing(object? sender, System.ComponentModel.CancelEventArgs e)
    {
        if (_closing) return;
        lock (_frameGate)
        {
            _closing = true;
            _latestFrame?.Release();
            _latestFrame = null;
            _previousFrame?.Release();
            _previousFrame = null;
            var pending = Interlocked.Exchange(ref _pending, null);
            if (pending != null) ArrayPool<byte>.Shared.Return(pending.Pixels);
        }
        e.Cancel = true;
        await _inputTransport.CloseAsync(async () => {
            await CancelPointer();
            if (_stopRelayOnClose && _socket.State == WebSocketState.Open)
                await Send(new { t = "shutdown" });
        });
        _ = Dispatcher.BeginInvoke(new Action(Close));
    }
}
