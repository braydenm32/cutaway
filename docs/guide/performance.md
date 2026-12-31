[← The manual](README.md)

# Performance: 4K and many sources

## Performance: 4K and many sources

- **Encoders:** an encoder turns pictures into a video file or a stream. Every
  recorded source, the program, the proxies and the stream each keep one busy,
  all at once. A Mac has a part of its chip just for this, the media engine;
  on Windows the graphics card does it.
  - The M-series Pro, Max and Ultra chips have more media engines than the
    base chips, and encode ProRes in hardware.
  - For lots of 4K, use H.265 or ProRes and moderate bitrates.
  - If the computer can't keep up, the status light (Now and the Log) says so, and
    frames are repeated in that file rather than anything stalling.
  - If the recording drive can't write as fast as the show records (a slow
    USB disk with many files and proxies), the Log says "can't keep up" as
    soon as a file is 10 seconds behind. Nothing is lost, but what's waiting
    is held in memory, so record to a faster drive or record fewer files.
  - With the encoder on **Automatic**, a file or stream whose encoder won't
    start (on Windows a graphics card can only run so many) moves
    to the next encoder on the list instead of failing, and the Log says so.
  - An encoder that stops during a recording, or goes 10 seconds without
    giving anything back, is started again, and that
    picture carries on in a new file. The same encoder gets the first tries,
    then the next on the list (see [Recording](features.md#recording)).
- **Drawing the picture:** the graphics card puts each scene together, and a 4K
  program is fine. Scenes with many 4K sources in small frames are the most
  work for it.
- **USB bandwidth:** several 4K USB capture devices on one bus can run out of
  bandwidth. Spread them across ports, or pick an MJPEG mode in the source's
  settings (Cutaway decodes it automatically).
