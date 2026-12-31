"""Sounds for the demo show, made up on the spot: its two pads, and the
guest's microphone. Usage: sounds.py <folder>"""

import math
import random
import struct
import sys
import wave


def save(name, seconds, sound, rate=48000):
    with wave.open(f"{sys.argv[1]}/{name}.wav", "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(b"".join(struct.pack("<h", int(32767 * max(-1, min(1, sound(i / rate))))) for i in range(int(seconds * rate))))


random.seed(1)
notes = [392, 494, 587, 784, 659, 587, 494, 587]
save("Opening", 8, lambda t: 0.3 * math.exp(-3 * (t % 0.5)) * math.sin(math.tau * notes[int(t * 2) % 8] * t))
save("Applause", 5, lambda t: 0.25 * random.uniform(-1, 1) * min(1, t * 3, (5 - t) / 2) * (0.6 + 0.4 * abs(math.sin(math.tau * 5 * t))))
save("guest", 6, lambda t: 0.02 * abs(math.sin(math.tau * 1.9 * t)) * math.sin(math.tau * 205 * t))
