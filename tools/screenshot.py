"""Saves a screenshot of the knob's screen as a PNG in screenshots/.

    py tools/screenshot.py            named by date and time
    py tools/screenshot.py music      saved as screenshots/music.png

Needs pc_agent.py running with the knob plugged in: the agent owns the USB
port, so this asks it for the picture.
"""
import socket
import sys

PORT = 47800   # must match SHOT_PORT in pc_agent/pc_agent.py


def main():
    name = sys.argv[1] if len(sys.argv) > 1 else ""
    try:
        with socket.create_connection(("127.0.0.1", PORT), timeout=20) as s:
            s.sendall(name.encode() + b"\n")
            print(s.makefile().read().strip() or "error: no reply from the agent")
    except ConnectionRefusedError:
        sys.exit("The PC agent isn't running. Start pc_agent/pc_agent.py first.")


if __name__ == "__main__":
    main()
