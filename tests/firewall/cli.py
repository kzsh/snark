# SPDX-License-Identifier: Apache-2.0
# cli.py tcp|udp host port -> prints OK or BLOCKED ; "hold" mode: connect, echo, wait for signal file, echo again
import socket, sys, time, os
k, h, p = sys.argv[1], sys.argv[2], int(sys.argv[3])
try:
    if k == "udp":
        s = socket.socket(type=socket.SOCK_DGRAM); s.settimeout(2); s.sendto(b"x", (h, p)); s.recvfrom(10)
    else:
        s = socket.create_connection((h, p), timeout=2); s.sendall(b"x"); assert s.recv(10) == b"x"
        if len(sys.argv) > 4:   # hold: report, wait for go file, test again
            print("OK1", flush=True)
            while not os.path.exists(sys.argv[4]): time.sleep(0.1)
            s.sendall(b"y"); assert s.recv(10) == b"y"
    print("OK")
except Exception as e:
    print("BLOCKED", type(e).__name__)
