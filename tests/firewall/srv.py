# SPDX-License-Identifier: Apache-2.0
# tiny TCP/UDP echo listeners: srv.py tcp:445 tcp:446 udp:53 ...
import socket, sys, threading
def tcp(p):
    s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind(("0.0.0.0", p)); s.listen(16)
    while True:
        c, _ = s.accept()
        def h(c=c):
            try:
                while (d := c.recv(100)):
                    c.sendall(d)
            except OSError: pass
        threading.Thread(target=h, daemon=True).start()
def udp(p):
    s = socket.socket(type=socket.SOCK_DGRAM); s.bind(("0.0.0.0", p))
    while True:
        d, a = s.recvfrom(100); s.sendto(d, a)
for a in sys.argv[1:]:
    k, p = a.split(":"); threading.Thread(target={"tcp": tcp, "udp": udp}[k], args=(int(p),), daemon=True).start()
threading.Event().wait()
