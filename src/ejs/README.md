yt-dlp's JavaScript challenge solver (https://github.com/yt-dlp/ejs, version 0.9.0, from the
`yt-dlp-ejs` package on PyPI), unchanged. `lib.min.js` bundles meriyah (ISC) and astring (MIT),
whose licenses are in its header; the rest is public domain (`LICENSE`, the Unlicense).

`jsc.rs` runs it with node once per YouTube player version, to cut the player's challenge
functions out of its 2.7 MB script, and then runs only those for each video.
