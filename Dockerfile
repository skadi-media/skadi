# Multi-stage build for the `skadi` daemon/CLI binary (SKADI-T-0064).
#
# Builder compiles the workspace's `skadi` bin in release mode AND builds the
# Leptos web UI (SKADI-T-0068) with trunk, embedding it into the binary via the
# `embed-ui` feature. The runtime stage is a slim Debian with just the shared
# libraries diesel links against (libsqlite3 + libpq — both backends compiled
# in, selected at runtime by SKADI_DATABASE_URL). No toolchain ships at runtime.

# --- ffprobe stage -------------------------------------------------------
# A minimal, statically-linked `ffprobe` for ONE field the pure-Rust probe cannot
# reach: **Dolby Vision** (SKADI-T-0569). DV is signalled per block rather than in
# the track header, so no header walk can see it — SKADI-T-0543 documented it as
# out of reach for exactly that reason.
#
# **Built from source rather than installed**, because Debian's `ffmpeg` package
# is a catastrophic way to obtain `ffprobe`: it links 213 shared libraries and
# costs **+376 MB** (97 MB base → 473 MB), dominated by things a header reader has
# no use for — libllvm15 (109 MB), libicu72 (36 MB), libflite1 (27 MB, a speech
# synthesiser), libgl1-mesa-dri (23 MB). Deleting the ffmpeg/ffplay binaries does
# not help; the libraries are the weight.
#
# This build is **2.77 MB, fully static**, with only the two demuxers skadi probes
# and the parsers that expose DV side data. No encoders, no filters, no network,
# no external codecs. The one transcoder the image carries is the separate
# `ffmpeg` below, for the opt-in M4B conversion (SKADI-T-0139).
FROM debian:bookworm-slim AS ffprobe-build
ARG FFMPEG_VERSION=7.1.1
# `nasm` is needed on x86 only: ffmpeg's configure refuses to build its x86
# assembly without it ("nasm/yasm not found or too old"). arm64 has no x86asm
# to assemble, which is why the first multi-arch run built arm64 cleanly and
# failed amd64 — the local Mac builds are arm64, so nobody had ever hit it
# (SKADI-T-0482, 2026-09-24). Installing it unconditionally keeps one command
# for both arches; it is a build-stage package and costs the final image
# nothing.
RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential curl ca-certificates xz-utils pkg-config nasm \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /ff
RUN curl -fsSL "https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VERSION}.tar.xz" -o ff.tar.xz \
    && tar xf ff.tar.xz --strip-components=1 \
    && rm ff.tar.xz
# The demuxer list decides what the library scan can SEE (SKADI-T-0583).
#
# It was originally scoped to the containers the in-process readers already
# handle, which is exactly backwards: ffprobe is only ever consulted for the ones
# they cannot read. Measured on the live library that gap hid 68 files — 58
# .m2ts, 8 .avi, 2 .ts — and a 54 GB Blu-ray remux among them is the single
# strongest repack candidate in the collection.
#
# Parsers matter for mpegts in particular: its stream types are not in a header
# to read, so without one ffprobe reports the container and nothing about what is
# inside it. `dca` and `ac3` are here to *identify* DTS and AC-3 tracks, which is
# the most important thing the streaming report says.
RUN ./configure \
        --disable-everything \
        --disable-doc --disable-htmlpages --disable-manpages --disable-podpages --disable-txtpages \
        --disable-network --disable-autodetect --disable-iconv --disable-alsa \
        --disable-sdl2 --disable-xlib --disable-zlib --disable-bzlib --disable-lzma \
        --disable-ffmpeg --disable-ffplay --enable-ffprobe \
        --enable-demuxer=matroska,mov,mp3,flac,ogg,wav,mpegts,mpegtsraw,avi,mpeg,asf,flv \
        --enable-parser=hevc,h264,aac,mpegaudio,flac,opus,vorbis,av1,ac3,dca,mpegvideo,mpeg4video,vc1 \
        --enable-protocol=file \
        --enable-static --disable-shared \
        --extra-ldflags=-static \
    && make -j"$(nproc)" ffprobe \
    && strip ffprobe \
    # Fail the build rather than ship something that cannot run: static linkage is
    # the whole point, since the runtime stage carries none of these libraries.
    && ./ffprobe -version > /dev/null \
    && ! ldd ffprobe 2>&1 | grep -q "=>"

# --- ffmpeg stage --------------------------------------------------------
# A minimal, static `ffmpeg` for three jobs: the opt-in audiobook conversion to
# a chapterized M4B (SKADI-T-0139, `import.audiobook_convert_to_m4b`, off by
# default), the browser audio stream (SKADI-T-0811): a video's audio converted
# to stereo AAC in MPEG-TS segments, the video copied, and the playable sound
# track (SKADI-T-0835): a film written again as MKV or MP4 with every stream
# copied and an AC-3 copy of its DTS or TrueHD main track added. Probing stays
# pure Rust plus the ffprobe above.
#
# Same source tree and the same reasoning as ffprobe: Debian's package would add
# hundreds of MB. This build has the audiobook inputs (MP3, AAC/M4A, FLAC,
# Ogg/Opus, WAV), the concat and ffmetadata inputs that join files and carry
# chapters, the native AAC encoder, and the ipod (M4B) muxer. For the stream:
# the library's video containers (the ffprobe list), the film audio decoders
# (AC-3, E-AC-3, DTS, TrueHD/MLP, PCM, MP2, WMA), the H.264 and HEVC decoders
# and parsers (stream copy reads their timing from them), the segment and
# MPEG-TS muxers and the Annex B bitstream filters TS needs. For the sound
# track: the AC-3 encoder and the Matroska muxer (MP4 is here already). No
# video encoder, no network, no external codecs.
FROM ffprobe-build AS ffmpeg-build
RUN make distclean \
    && ./configure \
        --disable-everything \
        --disable-doc --disable-htmlpages --disable-manpages --disable-podpages --disable-txtpages \
        --disable-network --disable-autodetect --disable-iconv --disable-alsa \
        --disable-sdl2 --disable-xlib --disable-zlib --disable-bzlib --disable-lzma \
        --disable-ffplay --disable-ffprobe --enable-ffmpeg \
        --enable-protocol=file,pipe \
        --enable-demuxer=concat,ffmetadata,mp3,mov,aac,flac,ogg,wav,matroska,mpegts,avi,mpeg,asf,flv \
        --enable-decoder=mp3,mp3float,aac,alac,flac,vorbis,opus,pcm_s16le,pcm_s24le,ac3,eac3,dca,truehd,mlp,mp2,pcm_s16be,pcm_s24be,pcm_s32le,pcm_bluray,pcm_dvd,wmav1,wmav2,wmapro,h264,hevc \
        --enable-parser=mpegaudio,aac,flac,vorbis,opus,h264,hevc,av1,ac3,dca,mlp,mpegvideo,mpeg4video,vc1 \
        --enable-encoder=aac,ac3 \
        --enable-muxer=ipod,mp4,segment,mpegts,matroska \
        --enable-filter=aresample,aformat,anull \
        --enable-bsf=aac_adtstoasc,h264_mp4toannexb,hevc_mp4toannexb \
        --enable-static --disable-shared \
        --extra-ldflags=-static \
    && make -j"$(nproc)" ffmpeg \
    && strip ffmpeg \
    # Fail the build rather than ship an ffmpeg that cannot do the job.
    && ./ffmpeg -hide_banner -encoders | grep -q " aac " \
    && ./ffmpeg -hide_banner -muxers | grep -q " ipod " \
    && ./ffmpeg -hide_banner -muxers | grep -q " segment " \
    && ./ffmpeg -hide_banner -muxers | grep -q " mpegts " \
    && ./ffmpeg -hide_banner -encoders | grep -q " ac3 " \
    && ./ffmpeg -hide_banner -muxers | grep -q " matroska " \
    && ./ffmpeg -hide_banner -demuxers | grep -q " matroska" \
    && ./ffmpeg -hide_banner -decoders | grep -q " ac3 " \
    && ./ffmpeg -hide_banner -decoders | grep -q " dca " \
    && ./ffmpeg -hide_banner -decoders | grep -q " truehd " \
    && ! ldd ffmpeg 2>&1 | grep -q "=>"

# --- build stage ---------------------------------------------------------
FROM rust:1-bookworm AS builder

# Pinned for reproducibility; bump deliberately. Matches the dev toolchain.
ARG TRUNK_VERSION=0.21.14

RUN apt-get update && apt-get install -y --no-install-recommends \
        libsqlite3-dev \
        libpq-dev \
        curl \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# Web UI toolchain: the wasm target + trunk (prebuilt binary for the build
# arch). trunk auto-fetches the matching wasm-bindgen + wasm-opt at build time.
RUN rustup target add wasm32-unknown-unknown \
    && arch="$(uname -m)" \
    && curl -fsSL "https://github.com/trunk-rs/trunk/releases/download/v${TRUNK_VERSION}/trunk-${arch}-unknown-linux-gnu.tar.gz" \
        | tar -xz -C /usr/local/bin trunk \
    && trunk --version

WORKDIR /src
COPY . .

# 1) Build the UI bundle into crates/skadi-web/dist (excluded from the workspace;
#    a stale host dist can't leak in — see .dockerignore).
RUN cd crates/skadi-web && trunk build --release
# 2) Compile the daemon with the UI embedded (rust-embed reads ../skadi-web/dist
#    at compile time, so this MUST run after the trunk build above).
#    The commit for `GET /system/status` (SKADI-T-0684) comes in as a build
#    arg, because `.git/` is not in the build context. Left empty, the binary
#    reports `unknown`. Declared here, not at the top, so a new commit does not
#    invalidate the trunk layer above.
ARG SKADI_BUILD_COMMIT=
RUN SKADI_BUILD_COMMIT="${SKADI_BUILD_COMMIT}" cargo build --release -p skadi-cli --features embed-ui

# --- runtime stage -------------------------------------------------------
FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
        libsqlite3-0 \
        libpq5 \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    # Explicit gid (SKADI-T-0487): `useradd --system` picks a gid from the
    # low system range — 999 on bookworm today — so the group the container
    # runs as was an accident of the base image. The compose files default
    # PGID to this value, so leaving it implicit means a base-image bump
    # could move the group out from under a library full of files.
    && groupadd --system --gid 999 skadi \
    && useradd --system --uid 1000 --gid 999 --create-home skadi

COPY --from=builder /src/target/release/skadi /usr/local/bin/skadi
# 2.77 MB, static, no runtime libraries needed (SKADI-T-0569).
COPY --from=ffprobe-build /ff/ffprobe /usr/local/bin/ffprobe
# Static, for the opt-in M4B conversion only (SKADI-T-0139).
COPY --from=ffmpeg-build /ff/ffmpeg /usr/local/bin/ffmpeg
# The Android APK the release built (SKADI-T-0637), when CI put one in
# apk-dist/; empty otherwise. The daemon serves it when its version_code is
# higher than the one published into SKADI_APK_DIR.
COPY apk-dist/ /usr/share/skadi/apk/

# Pre-create the cardigann definitions dir owned by `skadi`, so a FRESH named
# volume mounted at /data/definitions inherits skadi's ownership (Docker copies
# the image dir's owner to an empty volume). Without this the volume is root-owned
# and the daemon (uid 1000) can't seed its bundled definitions.
# The same for the poster cache volume at /data/posters (SKADI-T-0809).
RUN mkdir -p /data/definitions /data/posters && chown -R skadi:skadi /data

USER skadi
WORKDIR /home/skadi

# Inside a container we must bind beyond loopback for the port mapping to work.
ENV SKADI_BIND_ADDR=0.0.0.0:8080
EXPOSE 8080

ENTRYPOINT ["/usr/local/bin/skadi"]
CMD ["run"]
