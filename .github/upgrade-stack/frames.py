"""gdb: when a thread overflows its stack, the sizes of its largest frames."""
import gdb

gdb.execute("set pagination off")
gdb.execute("set print thread-events off")
gdb.execute("set breakpoint pending on")
gdb.execute("handle SIGPIPE SIGUSR1 nostop noprint pass")
gdb.execute("run")
frame, rows = gdb.newest_frame(), []
while frame is not None:
    try:
        up = frame.older()
        if up is not None:
            size = int(up.read_register("rsp")) - int(frame.read_register("rsp"))
            rows.append((size, frame.name() or "?"))
        frame = up
    except gdb.error as e:
        print("unwinding ended:", e)
        break
print("FRAMES", len(rows), "TOTAL", sum(s for s, _ in rows))
print("LARGEST")
for size, name in sorted(rows, reverse=True)[:40]:
    print(size, name[:300])
print("IN ORDER, from 2 KiB")
for size, name in rows:
    if size >= 2048:
        print(size, name[:220])
gdb.execute("kill")
