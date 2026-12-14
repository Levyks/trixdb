"""Opt-in TNS capture proxy for local diagnostics (goal-sanctioned).

Forwards TCP between a client and a TNS listener, hex-dumping every DATA
packet with direction, length and ASCII rendering. Credentials are never
parsed; the capture may contain authentication bytes — use only on loopback
with disposable test databases, and redact before sharing.

Usage: python tnsdump.py <listen-port> <target-port> [logfile]
"""
import socket, sys, threading, datetime

def hexdump(data, max_len=131072):
    out = []
    for off in range(0, min(len(data), max_len), 16):
        chunk = data[off:off+16]
        hexpart = " ".join(f"{b:02x}" for b in chunk)
        ascii_part = "".join(chr(b) if 32 <= b < 127 else "." for b in chunk)
        out.append(f"  {off:04x}  {hexpart:<48}  {ascii_part}")
    if len(data) > max_len:
        out.append(f"  ... ({len(data) - max_len} more bytes)")
    return "\n".join(out)

class Pipe(threading.Thread):
    def __init__(self, src, dst, direction, logfile, conn_id):
        super().__init__(daemon=True)
        self.src, self.dst, self.direction = src, dst, direction
        self.logfile, self.conn_id = logfile, conn_id

    def run(self):
        try:
            while True:
                data = self.src.recv(65536)
                if not data:
                    break
                ts = datetime.datetime.now().strftime("%H:%M:%S.%f")[:-3]
                with open(self.logfile, "a", encoding="utf-8") as f:
                    f.write(f"\n=== {ts} conn{self.conn_id} {self.direction} len={len(data)} ===\n")
                    f.write(hexdump(data) + "\n")
                self.dst.sendall(data)
        except OSError:
            pass
        finally:
            for s in (self.src, self.dst):
                try: s.shutdown(socket.SHUT_RDWR)
                except OSError: pass

def main():
    listen_port, target_port = int(sys.argv[1]), int(sys.argv[2])
    logfile = sys.argv[3] if len(sys.argv) > 3 else "tnsdump.log"
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", listen_port))
    srv.listen(8)
    print(f"[tnsdump] {listen_port} -> {target_port}, log: {logfile}", flush=True)
    conn_id = 0
    while True:
        client, _ = srv.accept()
        conn_id += 1
        target = socket.create_connection(("127.0.0.1", target_port))
        Pipe(client, target, "C->S", logfile, conn_id).start()
        Pipe(target, client, "S->C", logfile, conn_id).start()

if __name__ == "__main__":
    main()
