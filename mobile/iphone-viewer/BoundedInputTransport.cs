using System.Net.WebSockets;

namespace RemoteKit.IPhoneMirror;

// One transport per viewer. On a wedged send, disconnect this viewer so the
// relay can release its gesture without interrupting another viewer's lease.
internal sealed class BoundedInputTransport(
    Func<byte[], CancellationToken, Task> send, Action abort, TimeSpan budget)
{
    int _stopped;
    public bool IsStopped => Volatile.Read(ref _stopped) != 0;

    public async Task SendAsync(byte[] data)
    {
        if (IsStopped) return;
        using var deadline = new CancellationTokenSource(budget);
        try
        {
            // WaitAsync bounds even a transport which does not honour cancellation.
            await send(data, deadline.Token).WaitAsync(deadline.Token).ConfigureAwait(false);
        }
        catch (Exception ex) when (ex is OperationCanceledException or WebSocketException)
        {
            Stop();
        }
    }

    public async Task CloseAsync(Func<Task> release)
    {
        try
        {
            // Includes the existing input queue, not just the final up packet.
            await release().WaitAsync(budget).ConfigureAwait(false);
        }
        catch (Exception ex) when (ex is TimeoutException or OperationCanceledException or WebSocketException) { }
        finally { Stop(); }
    }

    void Stop()
    {
        if (Interlocked.Exchange(ref _stopped, 1) == 0) abort();
    }
}
