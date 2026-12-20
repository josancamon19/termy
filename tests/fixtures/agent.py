"""Offline PTY workload. Acknowledge each streamed update before the next one."""
import os
import tty


def send(text):
    body = ("\x1b[?2026h" + text + "\x1b[?2026l").encode()
    while body:
        body = body[os.write(1, body):]


def receive(expected):
    if os.read(0, 1) != expected:
        raise RuntimeError("Unexpected input byte")


tty.setraw(0)
send("\x1b[?1049h\x1b[?25l\x1b[2J\x1b[HOffline assistant\x1b[3;1H❯ ")
for turn in range(1, 13):
    question = f"render {turn:02}"
    for char in question:
        receive(char.encode())
        send(char)
    receive(b"\r")
    send(f"\x1b[5;1H\x1b[2K\x1b[33mWorking {turn:02}…\x1b[0m")
    receive(b"+")
    send(f"\x1b[5;1H\x1b[2K\x1b[1;32mAnswer {turn:02}\x1b[0m"
         "\x1b[7;1H┌──────────┬──────────┐\x1b[8;1H│ language │ 日本語   │"
         "\x1b[9;1H└──────────┴──────────┘")
    receive(b"+")
    send(f'\x1b[11;1H\x1b[36mlet result = {turn * turn};\x1b[0m'
         f'\x1b[13;1HComplete {turn:02}\x1b[15;1H› ')
    receive(b"+")
    send(f"\x1b[2J\x1b[HOffline assistant {turn:02}\x1b[3;1H❯ ")
receive(b"!")
send("\x1b[?25h\x1b[?1049lRestored")
