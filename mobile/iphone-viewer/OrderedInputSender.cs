namespace RemoteKit.IPhoneMirror;

// Preserve pointer/action boundaries while replacing only an unsent tail move.
// A slow websocket must not turn high-rate mouse input into stale gesture history.
internal sealed class OrderedInputSender(Func<byte[], Task> send)
{
    sealed class Pending(byte[] data, bool isMove)
    {
        public byte[] Data = data;
        public readonly bool IsMove = isMove;
        public readonly TaskCompletionSource Completion = new(TaskCreationOptions.RunContinuationsAsynchronously);
    }

    readonly object _gate = new();
    readonly LinkedList<Pending> _pending = new();
    bool _draining;
    long _coalescedMoves;
    int _maxPending;
    public long CoalescedMoves { get { lock (_gate) return _coalescedMoves; } }
    public int MaxPending { get { lock (_gate) return _maxPending; } }

    public Task Enqueue(byte[] data, bool isMove = false)
    {
        Pending item;
        bool start;
        lock (_gate)
        {
            if (isMove && _pending.Last is { Value.IsMove: true } tail)
            {
                tail.Value.Data = data;
                _coalescedMoves++;
                return tail.Value.Completion.Task;
            }
            item = new Pending(data, isMove);
            _pending.AddLast(item);
            _maxPending = Math.Max(_maxPending, _pending.Count);
            start = !_draining;
            _draining = true;
        }
        if (start) _ = DrainAsync();
        return item.Completion.Task;
    }

    async Task DrainAsync()
    {
        while (true)
        {
            Pending item;
            lock (_gate)
            {
                if (_pending.First is not { } head) { _draining = false; return; }
                item = head.Value;
                _pending.RemoveFirst();
            }
            try
            {
                await send(item.Data).ConfigureAwait(false);
                item.Completion.TrySetResult();
            }
            catch (Exception ex)
            {
                // A failed send must not strand an eventual release/shutdown.
                item.Completion.TrySetException(ex);
            }
        }
    }
}
