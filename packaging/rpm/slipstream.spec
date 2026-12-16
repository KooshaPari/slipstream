################################################################################
# slipstream  -  low-latency desktop/game streaming host (RPM for Fedora / Bazzite)
#
# Builds `slipstream-host` from source with cargo and installs the binary, the
# uinput udev rule (virtual gamepads), the systemd *user* unit, and the headless
# session helpers. Designed for COPR (build-from-SCM): COPR clones the repo and
# runs this spec; `cargo build` fetches crates over the network (COPR allows it).
#
# DEPENDENCIES NOT IN BASE FEDORA:
#   * ffmpeg / ffmpeg-libs with NVENC  -  from RPM Fusion *nonfree*. Enable it in
#     the COPR project (External Repositories) and on the target host.
#   * The NVIDIA driver (libnvidia-encode / libEGL_nvidia)  -  present on Bazzite's
#     -nvidia images; on plain Fedora install akmod-nvidia + xorg-x11-drv-nvidia-cuda.
#
# Bazzite already ships gamescope, PipeWire and the NVIDIA stack, so on Bazzite the
# only new runtime bits are ffmpeg-libs (RPM Fusion) + opus + libei.
################################################################################

Name:           slipstream
# Version/Release are overridable so CI can stamp a rolling snapshot: a canary main build passes
#   --define "ss_version 0.25.0" --define "ss_release 0.ci42.gdeadbee"
# (Release starting "0." sorts BEFORE the eventual "1" release; the canary base stays one minor
# ahead of the latest stable), a vX.Y.Z release tag passes the clean version with "ss_release 1".
# A plain `rpmbuild` (or COPR) with no defines builds 0.25.0-1.
Version:        %{?ss_version}%{!?ss_version:0.25.0}
Release:        %{?ss_release}%{!?ss_release:1}%{?dist}
Summary:        Low-latency desktop/game streaming host (Moonlight-compatible + slipstream/1)

License:        MIT OR Apache-2.0
URL:            https://github.com/vindeckyy/slipstream
# COPR SCM builds provide the checkout; for a tarball build, drop a git archive here:
Source0:        %{name}-%{version}.tar.gz

# slipstream-host is Linux-only and links system FFmpeg/PipeWire/Opus. The HOST is x86_64 only  -
# its encode stack is NVENC/QSV/AMF  -  but the CLIENT builds and runs fine on aarch64, so the spec
# accepts both arches and `--without host` (below) selects the client-only build.
ExclusiveArch:  x86_64 aarch64

# The zerocopy FFI links the NVIDIA driver's libcuda.so.1; rpm's auto-dep generator would turn
# that into a hard Requires on libcuda.so.1 (and we never want to pin the driver  -  NVENC/EGL come
# from whatever NVIDIA stack the host runs, expressed below as the weak xorg-x11-drv-nvidia-cuda
# Recommends). Drop it from the auto-Requires, mirroring the Debian package's NVIDIA filter.
%global __requires_exclude ^libcuda\\.so.*$

# Management web console subpackage (slipstream-web). OFF by default: building the Nitro SSR bundle
# (and running it) needs `bun`, which a plain rpmbuild / COPR mock chroot does NOT have. CI's builder
# image (ci/fedora-rpm.Dockerfile) DOES have bun and builds with `--with web`, so the GitHub RPM
# registry carries slipstream-web. COPR (no bun) builds host+client only  -  use the GitHub release assets for
# the console, or enable bun + `--with web` in the COPR project. Mirrors the Debian slipstream-web .deb.
%bcond_with web

# Plugin/script runner subpackage (slipstream-scripting). OFF by default for the same reason as web:
# building the bun bundle needs `bun`, absent from a plain rpmbuild / COPR mock chroot. CI's builder
# image has bun and builds with `--with scripting`, so the GitHub RPM registry carries it. Mirrors the
# Debian slipstream-scripting .deb.
%bcond_with scripting

# The HOST half of this spec (the slipstream package itself + the tray). ON by default, so an
# ordinary x86_64 build is unchanged. `--without host` drops the host binary, the tray, the
# headless-session data, the firewalld services and the main %%files section entirely, leaving
# only slipstream-client  -  which is what an aarch64 build produces, since the host's encode stack
# (NVENC/QSV/AMF) is x86 and the client's is not. Omitting the main %%files is what stops rpm
# from emitting an empty `slipstream` package alongside the client.
%bcond_without host

# --- Build toolchain ---------------------------------------------------------
BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc
BuildRequires:  gcc-c++
BuildRequires:  clang
BuildRequires:  clang-devel
BuildRequires:  cmake
BuildRequires:  nasm
BuildRequires:  pkgconfig
BuildRequires:  systemd-rpm-macros
# Link-time system libraries (the -sys crates probe these via pkg-config):
BuildRequires:  pkgconfig(libpipewire-0.3)
BuildRequires:  pkgconfig(libspa-0.2)
BuildRequires:  pkgconfig(wayland-client)
BuildRequires:  pkgconfig(xkbcommon)
BuildRequires:  pkgconfig(opus)
# FFmpeg dev headers with NVENC  -  from RPM Fusion (ffmpeg-devel), NOT ffmpeg-free.
# Version-agnostic: ffmpeg-sys-next auto-detects the installed FFmpeg, so this builds
# against FFmpeg 7.x (libavcodec 61, e.g. Fedora 43 / Bazzite) or 8.x (libavcodec 62).
BuildRequires:  pkgconfig(libavcodec)
BuildRequires:  pkgconfig(libavformat)
BuildRequires:  pkgconfig(libavutil)
# Zero-copy GPU path: src/zerocopy/ links libGL + libgbm (mesa) via hand-rolled FFI.
BuildRequires:  pkgconfig(gl)
BuildRequires:  pkgconfig(gbm)
# The client subpackage (GTK4 shell + SDL3 gamepads + the Vulkan session streamer).
BuildRequires:  pkgconfig(gtk4)
BuildRequires:  pkgconfig(libadwaita-1)
BuildRequires:  pkgconfig(sdl3)
# The client's ss-ffvk crate runs bindgen over FFmpeg's libavutil/hwcontext_vulkan.h, which
# #include <vulkan/vulkan.h>  -  provided by vulkan-headers (Fedora).
BuildRequires:  vulkan-headers
# It ALSO links the NVIDIA CUDA driver lib (-lcuda) via FFI, so libcuda.so must be present
# at LINK time. A normal NVIDIA host (or Bazzite -nvidia) has it; a headless COPR/koji builder
# without a GPU does NOT  -  point %build at the CUDA toolkit stub (.../stubs/libcuda.so) there,
# e.g. `ln -s $(rpm -ql cuda-cudart-devel | grep stubs/libcuda.so | head -1) /usr/lib64/`.
# (Proper fix tracked separately: make the cuda/gbm/GL FFI dlopen-based like khronos-egl.)

# --- Runtime -----------------------------------------------------------------
Requires:       pipewire
Requires:       wireplumber
# The host captures the sink monitor through NATIVE PipeWire (audio/linux.rs) and never opens a
# Pulse socket itself  -  the shim is for the GAMES, which commonly emit through the PulseAudio
# API. Weak-dep, because `pipewire-pulseaudio` CONFLICTS with `pulseaudio`: as a hard Requires it
# made the host uninstallable for anyone running real PulseAudio, which serves those games just
# as well. Fedora installs pipewire-pulseaudio by default, so the default box is unaffected.
Recommends:     pipewire-pulseaudio
Requires:       opus
Requires:       libei
# FFmpeg runtime with NVENC (RPM Fusion). Weak-dep so the package installs even if
# the user hasn't enabled RPM Fusion yet, but it WILL fail to encode without it.
Recommends:     ffmpeg-libs
# A compositor to drive. Bazzite ships gamescope; the others are user choice.
Recommends:     gamescope
Suggests:       kwin
Suggests:       mutter
# NVENC + GPU EGL come from the NVIDIA driver; on Bazzite the -nvidia image has it.
Recommends:     (xorg-x11-drv-nvidia-cuda if xorg-x11-drv-nvidia)
# VAAPI encode drivers for AMD (radeonsi) / Intel (iHD)  -  the auto-selected VAAPI backend on a
# non-NVIDIA GPU. NOTE: Fedora's stock mesa-va-drivers has HEVC/AV1 *disabled* (patents); full
# encode needs mesa-va-drivers-freeworld from RPM Fusion (same nonfree repo as ffmpeg-libs).
Recommends:     mesa-va-drivers
Recommends:     intel-media-driver
# The management web console (pairing + status) every user needs  -  a separate noarch subpackage.
# Weak-dep so `dnf install slipstream` pulls it where it exists (the GitHub release assets); harmless where
# it doesn't (a COPR build without `--with web` simply has no slipstream-web to satisfy).
Recommends:     slipstream-web
# The plugin/script runner (host automation on bun). Same weak-dep story: pulled where it exists,
# harmless where a `--with scripting`-less build didn't produce it. Its systemd --user unit ships
# disabled  -  the runner is inert until you add scripts/plugins.
Recommends:     slipstream-scripting

%description
slipstream is a Linux-first, low-latency desktop and game streaming host. It speaks
the Moonlight/GameStream protocol (pair a stock Moonlight client) and its own native
slipstream/1 protocol (GF(2^16) Leopard FEC + AES-GCM, mid-stream mode renegotiation,
client microphone passthrough). Each session gets a virtual output at the client's
exact resolution and refresh via a per-compositor backend (KWin, gamescope, Mutter,
Sway/wlroots), captured zero-copy (dmabuf -> CUDA -> NVENC) and split-encoded above
~1 Gpix/s. Input (mouse/keyboard/gamepads) is injected back into the session.

%package client
Summary:        Low-latency desktop/game streaming client (slipstream/1, GTK4)
# Audio playback / mic capture want the PipeWire daemon; degrade gracefully without it.
Recommends:     pipewire
Recommends:     wireplumber
# The session streamer loads libvulkan at runtime (ash) for its ash/Skia presenter + Vulkan
# Video decode. vulkan-loader provides libvulkan.so.1; the ICD is the GPU's mesa/NVIDIA driver.
Requires:       vulkan-loader

%description client
The native Linux client for slipstream. Discovers hosts on the LAN (mDNS), trusts
them via certificate pinning with a SPAKE2 PIN pairing ceremony, and streams HEVC
video (GF(2^16) Leopard FEC + AES-GCM over UDP, QUIC control plane) with Opus
audio, microphone passthrough, and full gamepad support including DualSense
touchpad, motion, adaptive triggers and lightbar through SDL3. The host creates a
virtual output at exactly this client's resolution and refresh rate  -  no scaling.

%if %{with web}
%package web
Summary:        slipstream management web console (Nitro SSR on bun + React)
# Runtime is BUN (the console uses Nitro's `bun` preset + a Bun.serve TLS entry  -  node can't
# run it). Bun isn't in Fedora repos, so we VENDOR a bun binary into the package, which makes this
# subpackage arch-specific (it can no longer be noarch). No system nodejs/bun dependency.

%description web
The browser console for a slipstream streaming host: status, paired devices, and the SPAKE2
PIN pairing flow every client needs. Runs as a systemd --user service on port 3000 over HTTPS
(HTTP/1.1 over TLS, with the host's own identity cert), login-gated (a password generated on first
start), proxying the host's loopback HTTPS management API with a bearer token injected server-side
(never sent to the browser). Auto-wired to the host on a packaged install  -  it sources the host's
mgmt token, identity cert, and a generated login password, no env editing. Bundles its own bun
runtime. Enable with `systemctl --user enable --now slipstream-web`.
%endif

%if %{with scripting}
%package scripting
Summary:        slipstream plugin/script runner (Effect SDK on bun)
# Runtime is BUN  -  the runner import()s the operator's .ts plugin files, which only bun can do. bun
# isn't in Fedora repos, so we VENDOR it into the package (arch-specific, not noarch). The runner
# itself is bundled to ONE self-contained JS (effect + SDK inlined), so no node_modules ship.

%description scripting
The plugin/script runner for a slipstream streaming host: it discovers loose scripts under
~/.config/slipstream/scripts and installed slipstream-plugin-* packages under ~/.config/slipstream/
plugins, and supervises each as an Effect fiber (capped-jittered restart; SIGTERM shuts the whole
tree down structurally so plugin finalizers run). A plugin auto-wires to the host's mgmt token +
identity cert on the same box  -  no env editing. Bundles its own bun runtime. OPT-IN: the systemd
--user unit ships disabled (the runner is inert until you add scripts/plugins). Enable with
`systemctl --user enable --now slipstream-scripting`.
%endif

%prep
%autosetup -n %{name}-%{version}

%build
# Release build of the host + client binaries (the workspace also has the core lib).
# cargo fetches crates over the network; COPR build hosts allow this.
export RUSTFLAGS="%{?build_rustflags}"
# Use the toolchain baked into the builder image as-is, ignoring rust-toolchain.toml. The toml
# floats `channel = "stable"` and requests rustfmt/clippy (lint-only  -  not needed for a build); when
# a newer stable lands upstream, that combination makes rustup try to UPDATE the baked, minimal-
# profile `stable` toolchain in place, and the in-image OverlayFS rejects the staging rename with
# EXDEV ("Invalid cross-device link"), failing %build. RUSTUP_TOOLCHAIN bypasses the toml so rustup
# neither re-resolves the channel nor adds components  -  it just builds with what's installed.
export RUSTUP_TOOLCHAIN=stable
# Stamp the exact NVR into the binary for --version / mgmt /health provenance (build.rs reads it).
export SLIPSTREAM_BUILD_VERSION="%{version}-%{release}"
# --locked: reproducible from (commit + Cargo.lock), matching the .deb build path.
# slipstream-client-session is the Vulkan/Skia streamer the shell execs for a connect  -  both
# client binaries must ship or streaming from the desktop client breaks.
# --features slipstream-host/nvenc: the direct-SDK NVENC path (real RFI + recovery anchor on Linux
# NVIDIA; design/linux-direct-nvenc.md). AMD/Intel-safe  -  the NVENC/CUDA entry points are dlopen'd
# at runtime (no link-time dep; __requires_exclude already drops libcuda), so the binary starts
# driver-less; the encoder engages only on a CUDA frame (default on NVIDIA; SLIPSTREAM_NVENC_DIRECT=0
# opts back to libav)  -  the `cuda` gate keeps AMD/Intel on VAAPI regardless.
# --features slipstream-host/vulkan-encode: the AMD/Intel twin  -  a raw VK_KHR_video_encode_h265 backend
# with real RFI (clean P-frame recovery anchor via DPB reference slots; design/linux-vulkan-video-encode.md).
# Pure Rust `ash` (no new lib / no link-time dep); default on for HEVC (SLIPSTREAM_VULKAN_ENCODE=0 opts
# back to libav VAAPI), and a failed open falls back to VAAPI so unsupported devices degrade gracefully.
%if %{with host}
cargo build --release --locked --features slipstream-host/nvenc,slipstream-host/vulkan-encode \
  -p slipstream-host -p slipstream-client-linux -p slipstream-client-session -p slipstream-cli \
  -p ss-update
%else
# Client-only (aarch64): no host crate, so none of the encode features apply. ss-update still
# builds  -  the client subpackage ships its own copy for `slipstream-client --apply-update`.
cargo build --release --locked -p slipstream-client-linux -p slipstream-client-session \
  -p slipstream-cli -p ss-update
%endif
# The status tray in its OWN cargo invocation  -  load-bearing, not tidiness. Cargo unifies features
# across everything in one build, so co-building the tray with the host pulls the host's
# ashpd -> zbus/tokio onto the tray's shared zbus; the tray (ksni async-io + blocking, no tokio
# runtime by design) then panics at startup ("there is no reactor running, must be called from the
# context of a Tokio 1.x runtime"). Built alone, its zbus stays on async-io. (Same split the .deb does.)
%if %{with host}
cargo build --release --locked -p slipstream-tray
%endif

%if %{with web}
# Management web console: build the Nitro SSR bundle with bun (the `bun` preset + our Bun.serve
# TLS entry). bun is both the build tool AND the runtime (vendored in %%install below).
(cd web && bun install --frozen-lockfile && bun run build)
if ! grep -q 'Bun\.serve' web/.output/server/index.mjs; then
  echo "ERROR: web build is not a bun bundle  -  need the 'bun' preset + custom entry" >&2
  exit 1
fi
%endif

%if %{with scripting}
# Plugin/script runner: bundle the SDK's runner CLI to ONE self-contained JS with bun
# (`--target=bun` inlines effect + the SDK; the dynamic plugin import stays a runtime import). bun is
# both the build tool AND the vendored runtime (in %%install below).
(cd sdk && bun install --frozen-lockfile --ignore-scripts && \
  bun build src/runner-cli.ts --target=bun --outfile=../runner-cli.js)
if ! grep -q 'attempt=' runner-cli.js; then
  echo "ERROR: runner bundle missing the dynamic plugin import  -  wrong build" >&2
  exit 1
fi
%endif

%install
%if %{with host}
# Binary
install -Dm0755 target/release/slipstream-host %{buildroot}%{_bindir}/slipstream-host

# udev rule  -  /dev/uinput access for virtual gamepads (input group).
install -Dm0644 scripts/60-slipstream.rules %{buildroot}%{_udevrulesdir}/60-slipstream.rules

# Managed gamescope takeover on DM-autologin boxes (Nobara's plasmalogin): a root helper + polkit
# action let the host stop/restore the display manager for the stream without a hand-installed
# polkit rule. The helper derives the DM unit itself  -  callers can't name arbitrary units.
install -Dm0755 scripts/ss-dm-helper %{buildroot}%{_libexecdir}/slipstream/ss-dm-helper
install -Dm0644 scripts/io.slipstream.dm-helper.policy %{buildroot}%{_datadir}/polkit-1/actions/io.slipstream.dm-helper.policy

# vhci-hcd autoload  -  the usbip transport that makes the virtual Steam Deck controller a
# real USB device (Steam Input only adopts those; the UHID fallback is invisible to Steam).
install -Dm0644 scripts/slipstream-modules.conf %{buildroot}%{_prefix}/lib/modules-load.d/slipstream.conf

# UDP socket-buffer tuning (32 MB)  -  without it the kernel clamps the host's SO_SNDBUF to ~416 KB
# and high-bitrate frames overflow it (send-side loss). systemd-sysctl applies it at boot.
install -Dm0644 scripts/99-slipstream-net.conf %{buildroot}%{_prefix}/lib/sysctl.d/99-slipstream-net.conf

# Web-console-triggered updates (host-update-from-web-console.md §7): the dep-free root
# helper + its oneshot system unit + the polkit rule scoping it to the (shipped-empty)
# slipstream-update group. Also rides into the Bazzite sysext image via rpm2cpio.
install -Dm0755 target/release/ss-update %{buildroot}%{_libexecdir}/slipstream/ss-update
install -Dm0644 packaging/linux/slipstream-update.service %{buildroot}%{_unitdir}/slipstream-update.service
install -Dm0644 packaging/linux/49-slipstream-update.rules %{buildroot}%{_datadir}/polkit-1/rules.d/49-slipstream-update.rules

# systemd *user* unit (the host runs in the graphical session, not as root).
install -Dm0644 scripts/slipstream-host.service %{buildroot}%{_userunitdir}/slipstream-host.service
# The source unit's ExecStart points at the dev source tree; a packaged install has the binary at
# %{_bindir}. Rewrite it so a fresh install (no hand-rolled unit) starts the installed binary.
sed -i 's#%h/slipstream/target/release/slipstream-host#%{_bindir}/slipstream-host#' %{buildroot}%{_userunitdir}/slipstream-host.service
# Optional drop-in for a DESKTOP-LOGIN host: binds the host to graphical-session.target so a
# Plasma/GNOME restart restarts it instead of leaving it on a dead compositor connection. Shipped
# under %{_datadir}/%{name} (NOT as an active drop-in) because it is wrong for the appliance route  -
# the operator copies it into ~/.config/systemd/user/slipstream-host.service.d/ when they want it.
install -Dm0644 scripts/slipstream-host-desktop-session.conf %{buildroot}%{_datadir}/%{name}/slipstream-host-desktop-session.conf

# Install-kind + channel marker, read by the host's update-check surface. `ss_channel` is defined
# by build-rpm.sh (canary
# when the release override starts `0.ci`); a plain local rpmbuild is stable.
printf 'dnf %{?ss_channel}%{!?ss_channel:stable}\n' > %{buildroot}%{_datadir}/%{name}/install-kind

# Optional headless KDE session unit (the kwin streaming appliance): brings up `kwin --virtual` on
# wayland-kde via the packaged run-headless-kde.sh, so the host's kwin backend has a session whose
# privileged screencast protocol it can bind. Repoint its ExecStart from the dev source tree to the
# installed script. NOT enabled by default  -  only kwin-backend hosts (e.g. Fedora/Ubuntu KDE) need it.
install -Dm0644 scripts/slipstream-kde-session.service %{buildroot}%{_userunitdir}/slipstream-kde-session.service
sed -i 's#%h/slipstream/scripts/headless/run-headless-kde.sh#%{_datadir}/%{name}/headless/run-headless-kde.sh#' %{buildroot}%{_userunitdir}/slipstream-kde-session.service

# KWin authorization for Desktop-mode (KWin) streaming: a non-launcher .desktop whose
# X-KDE-Wayland-Interfaces grants the host the restricted zkde_screencast (virtual output) +
# fake_input globals on an interactive Plasma session. Must ship with the host so it is present
# before the host first connects (KWin caches the per-exe grant). Replaces the old manual
# KWIN_WAYLAND_NO_PERMISSION_CHECKS hack for the screencast permission.
install -Dm0644 packaging/linux/io.slipstream.Host.desktop \
                %{buildroot}%{_datadir}/applications/io.slipstream.Host.desktop

# Status tray: the per-user SNI icon + its XDG autostart entry (self-gating: --autostart exits
# silently for users who don't run a host) + the hicolor status icons it names.
install -Dm0755 target/release/slipstream-tray %{buildroot}%{_bindir}/slipstream-tray
install -Dm0644 packaging/linux/io.slipstream.Tray.desktop \
                %{buildroot}%{_sysconfdir}/xdg/autostart/io.slipstream.Tray.desktop
for sz in 22x22 48x48; do
  for png in packaging/linux/icons/hicolor/$sz/apps/*.png; do
    install -Dm0644 "$png" %{buildroot}%{_datadir}/icons/hicolor/$sz/apps/"$(basename "$png")"
  done
done
%endif

# --- client subpackage ---
install -Dm0755 target/release/slipstream-client %{buildroot}%{_bindir}/slipstream-client
# The session streamer the shell execs for a connect (resolved as its sibling in %{_bindir}).
install -Dm0755 target/release/slipstream-session %{buildroot}%{_bindir}/slipstream-session
# The headless CLI (design/client-architecture-split.md §4).
install -Dm0755 target/release/slipstream %{buildroot}%{_bindir}/slipstream
install -Dm0644 packaging/linux/io.slipstream.desktop \
                %{buildroot}%{_datadir}/applications/io.slipstream.desktop
# The app icon the desktop entry (and the About dialog) name. Without it the launcher falls
# back to a generic monitor glyph, which is what shipped until now.
install -Dm0644 packaging/linux/icons/hicolor/scalable/apps/io.slipstream.svg \
                %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/io.slipstream.svg
# DualSense hidraw access (full pad fidelity through SDL's HIDAPI driver).
install -Dm0644 scripts/70-slipstream-client.rules \
                %{buildroot}%{_udevrulesdir}/70-slipstream-client.rules
# UDP receive-buffer tuning (32 MB)  -  the client asks for a 32 MB SO_RCVBUF; without raising
# net.core.rmem_max the kernel clamps it and high-bitrate streams overflow at the receiver
# (measured: 4 MB cap = 31.6% loss at 2 Gbps, 32 MB = 0%). Distinct filename from the host's so
# both can be installed on one box.
install -Dm0644 scripts/99-slipstream-client-net.conf \
                %{buildroot}%{_prefix}/lib/sysctl.d/99-slipstream-client-net.conf

# One-tap client updates (`slipstream-client --apply-update`, which is what the Decky plugin
# runs): the same root helper the host subpackage ships, under the CLIENT's own paths. Separate
# paths are not tidiness  -  rpm refuses two subpackages owning one file, and a client-only box
# (a Deck, an aarch64 build with %%{without host}) must be able to install this on its own.
install -Dm0755 target/release/ss-update %{buildroot}%{_libexecdir}/slipstream/ss-update-client
install -Dm0644 packaging/linux/slipstream-client-update.service \
                %{buildroot}%{_unitdir}/slipstream-client-update.service
sed -i 's#%{_libexecdir}/slipstream/ss-update#%{_libexecdir}/slipstream/ss-update-client#' \
       %{buildroot}%{_unitdir}/slipstream-client-update.service
install -Dm0644 packaging/linux/49-slipstream-client-update.rules \
                %{buildroot}%{_datadir}/polkit-1/rules.d/49-slipstream-client-update.rules
# Install-kind + channel marker for the CLIENT, read by `slipstream-client --check-update`. Its
# own DIRECTORY, and its own filename: the host subpackage claims %{_datadir}/%{name}/*
# with a glob, so a sibling file there would be owned by both and `dnf install slipstream
# slipstream-client` would fail on the conflict.
install -d %{buildroot}%{_datadir}/slipstream-client
printf 'dnf %{?ss_channel}%{!?ss_channel:stable}\n' > %{buildroot}%{_datadir}/slipstream-client/install-kind

%if %{with host}
# Headless session helpers + example config + OpenAPI doc (reference material).
install -d %{buildroot}%{_datadir}/%{name}/headless
install -Dm0755 scripts/headless/run-headless-kde.sh   %{buildroot}%{_datadir}/%{name}/headless/run-headless-kde.sh
install -Dm0755 scripts/headless/run-headless-sway.sh  %{buildroot}%{_datadir}/%{name}/headless/run-headless-sway.sh
# RemoteDesktop grant pre-seed for headless libei input (run-headless-kde.sh copies it in).
install -Dm0644 scripts/headless/kde-authorized        %{buildroot}%{_datadir}/%{name}/headless/kde-authorized
# Virtual "Slipstream" speaker (null sink the host captures/streams; run-headless-kde.sh installs it).
install -Dm0644 scripts/headless/slipstream-sink.conf   %{buildroot}%{_datadir}/%{name}/headless/slipstream-sink.conf
install -Dm0644 scripts/host.env.example               %{buildroot}%{_datadir}/%{name}/host.env.example
install -Dm0644 packaging/bazzite/host.env             %{buildroot}%{_datadir}/%{name}/host.env.bazzite
install -Dm0644 packaging/kde/host.env                 %{buildroot}%{_datadir}/%{name}/host.env.kde
# Bazzite KDE Desktop-mode one-shot setup (seeds the RemoteDesktop grant for libei input; the
# screencast/virtual-output grant ships as io.slipstream.Host.desktop, installed above).
install -d %{buildroot}%{_datadir}/%{name}/bazzite
install -Dm0755 packaging/bazzite/kde-desktop-setup.sh %{buildroot}%{_datadir}/%{name}/bazzite/kde-desktop-setup.sh
# Layered-update helper for rpm-ostree hosts: `rpm-ostree upgrade` only re-resolves layered
# packages when the BASE changes, so a frozen Bazzite base pins slipstream forever. The script
# forces a re-resolve of just this layer (--uninstall + --install of the same names in one
# transaction). It is exactly the command ss-update-check hands an rpm-ostree host
# (`sudo /usr/share/slipstream/update-slipstream.sh`, crates/ss-update-check/src/check/detect.rs), so it
# has to exist at that path  -  an ostree box has no repo checkout to run it from. It only shells
# out to rpm-ostree/rpm/systemctl, so the installed copy is self-contained. Top level, not
# bazzite/, because the hint (and any Fedora-Atomic host) names that path.
install -Dm0755 packaging/bazzite/update-slipstream.sh %{buildroot}%{_datadir}/%{name}/update-slipstream.sh
# Headless GAME-mode fix: a gamescope-session-plus sessions.d drop-in that falls back to gamescope's
# headless backend when no display is connected (so "Switch to Game Mode" works on a display-less
# streaming host instead of crashing + 5-striking back to desktop). No-op on display-attached boxes.
# Sourced by gamescope-session-plus as /etc/gamescope-session-plus/sessions.d/steam (after its
# /usr/share defaults). Harmless on non-gamescope systems (the file is simply never read).
install -Dm0644 packaging/bazzite/gamescope-headless-session \
                %{buildroot}/etc/gamescope-session-plus/sessions.d/steam
install -Dm0644 api/openapi.json                  %{buildroot}%{_datadir}/%{name}/openapi.json
# firewalld service definitions (shared across all Linux packaging). Fedora/RHEL enable firewalld by
# default, so these matter here; NOT auto-enabled  -  %post prints the enable command. Owned by the
# firewalld package's dir; we drop only the files (same pattern as the sysctl.d file above).
install -Dm0644 packaging/linux/slipstream-gamestream.xml \
                %{buildroot}%{_prefix}/lib/firewalld/services/slipstream-gamestream.xml
install -Dm0644 packaging/linux/slipstream-native.xml \
                %{buildroot}%{_prefix}/lib/firewalld/services/slipstream-native.xml
# Web console opener (TCP 47992)  -  only meaningful with the web subpackage, opened deliberately.
install -Dm0644 packaging/linux/slipstream-web.xml \
                %{buildroot}%{_prefix}/lib/firewalld/services/slipstream-web.xml
%endif

%if %{with web}
# --- web console subpackage (slipstream-web) ---
install -d %{buildroot}%{_datadir}/slipstream-web/.output
cp -r web/.output/server %{buildroot}%{_datadir}/slipstream-web/.output/server
cp -r web/.output/public %{buildroot}%{_datadir}/slipstream-web/.output/public
# Vendor the bun runtime (the build env's bun  -  the CI rpm image) into
# a private libexec dir so it never collides with a system-wide bun on PATH. This is why the web
# subpackage is arch-specific (above): bun is a native binary.
install -Dm0755 "$(command -v bun)" %{buildroot}%{_libexecdir}/slipstream-web/bun
# PATH-stable launcher (matches the .deb's /usr/bin/slipstream-web-server)  -  runs on the vendored bun.
cat > %{buildroot}%{_bindir}/slipstream-web-server <<'WRAP'
#!/bin/sh
exec /usr/libexec/slipstream-web/bun /usr/share/slipstream-web/.output/server/index.mjs "$@"
WRAP
chmod 0755 %{buildroot}%{_bindir}/slipstream-web-server
# systemd --user units: the console runs per-user; web-init generates the login password.
install -Dm0644 scripts/slipstream-web.service      %{buildroot}%{_userunitdir}/slipstream-web.service
install -Dm0644 scripts/slipstream-web-init.service %{buildroot}%{_userunitdir}/slipstream-web-init.service
install -Dm0755 scripts/web-init.sh                %{buildroot}%{_datadir}/slipstream-web/web-init.sh
install -Dm0644 web/web.env.example                %{buildroot}%{_datadir}/slipstream-web/web.env.example
%endif

%if %{with scripting}
# --- plugin/script runner subpackage (slipstream-scripting) ---
install -Dm0644 runner-cli.js %{buildroot}%{_datadir}/slipstream-scripting/runner-cli.js
# Vendor the build env's bun (arch-specific, like the web subpackage) into a private libexec dir.
install -Dm0755 "$(command -v bun)" %{buildroot}%{_libexecdir}/slipstream-scripting/bun
# PATH-stable launcher (matches the .deb's /usr/bin/slipstream-scripting)  -  runs the bundle on bun.
cat > %{buildroot}%{_bindir}/slipstream-scripting <<'WRAP'
#!/bin/sh
exec /usr/libexec/slipstream-scripting/bun /usr/share/slipstream-scripting/runner-cli.js "$@"
WRAP
chmod 0755 %{buildroot}%{_bindir}/slipstream-scripting
# systemd --user unit  -  installed but NOT auto-enabled (opt-in; the runner is inert until you add
# scripts/plugins). Enable with `systemctl --user enable --now slipstream-scripting`.
install -Dm0644 scripts/slipstream-scripting.service %{buildroot}%{_userunitdir}/slipstream-scripting.service
%endif

%if %{with host}
%files
%license LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES.txt
%doc README.md packaging/README.md
%{_bindir}/slipstream-host
%{_bindir}/slipstream-tray
%{_udevrulesdir}/60-slipstream.rules
%dir %{_libexecdir}/slipstream
%{_libexecdir}/slipstream/ss-dm-helper
%{_libexecdir}/slipstream/ss-update
%{_unitdir}/slipstream-update.service
%{_datadir}/polkit-1/rules.d/49-slipstream-update.rules
%{_datadir}/polkit-1/actions/io.slipstream.dm-helper.policy
%{_prefix}/lib/modules-load.d/slipstream.conf
%{_prefix}/lib/sysctl.d/99-slipstream-net.conf
%{_prefix}/lib/firewalld/services/slipstream-gamestream.xml
%{_prefix}/lib/firewalld/services/slipstream-native.xml
%{_prefix}/lib/firewalld/services/slipstream-web.xml
%{_userunitdir}/slipstream-host.service
%{_userunitdir}/slipstream-kde-session.service
%{_datadir}/applications/io.slipstream.Host.desktop
%{_sysconfdir}/xdg/autostart/io.slipstream.Tray.desktop
%{_datadir}/icons/hicolor/*/apps/slipstream-tray*.png
%dir /etc/gamescope-session-plus
%dir /etc/gamescope-session-plus/sessions.d
%config(noreplace) /etc/gamescope-session-plus/sessions.d/steam
%dir %{_datadir}/%{name}
%{_datadir}/%{name}/*
%endif

%files client
%license LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES.txt
%{_bindir}/slipstream-client
%{_bindir}/slipstream-session
%{_bindir}/slipstream
%{_datadir}/applications/io.slipstream.desktop
%{_datadir}/icons/hicolor/scalable/apps/io.slipstream.svg
%{_udevrulesdir}/70-slipstream-client.rules
%{_prefix}/lib/sysctl.d/99-slipstream-client-net.conf
# Co-owned with the host subpackage (rpm allows that for DIRECTORIES, unlike files) so a
# client-only install  -  the aarch64 `%%{without host}` build  -  still owns the dir it created.
%dir %{_libexecdir}/slipstream
%{_libexecdir}/slipstream/ss-update-client
%{_unitdir}/slipstream-client-update.service
%{_datadir}/polkit-1/rules.d/49-slipstream-client-update.rules
%dir %{_datadir}/slipstream-client
%{_datadir}/slipstream-client/install-kind

%if %{with web}
%files web
%license LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES.txt
%{_bindir}/slipstream-web-server
%dir %{_libexecdir}/slipstream-web
%{_libexecdir}/slipstream-web/bun
%dir %{_datadir}/slipstream-web
%{_datadir}/slipstream-web/.output
%{_datadir}/slipstream-web/web-init.sh
%{_datadir}/slipstream-web/web.env.example
%{_userunitdir}/slipstream-web.service
%{_userunitdir}/slipstream-web-init.service
%endif

%if %{with scripting}
%files scripting
%license LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES.txt
%{_bindir}/slipstream-scripting
%dir %{_libexecdir}/slipstream-scripting
%{_libexecdir}/slipstream-scripting/bun
%dir %{_datadir}/slipstream-scripting
%{_datadir}/slipstream-scripting/runner-cli.js
%{_userunitdir}/slipstream-scripting.service
%endif

%post client
# The (empty) opt-in group for one-tap client updates  -  nobody is auto-added. Also created by
# the host subpackage's %%post; groupadd is idempotent, so whichever lands first wins and the
# other is a no-op.
getent group slipstream-update >/dev/null 2>&1 || groupadd --system slipstream-update 2>/dev/null || :
# Pick up the DualSense hidraw rule without a reboot (best-effort; on rpm-ostree it
# applies on the next boot into the layered deployment).
udevadm control --reload-rules 2>/dev/null || :
udevadm trigger --subsystem-match=hidraw 2>/dev/null || :
# Apply the UDP recv-buffer tuning now (also auto-applied at boot by systemd-sysctl; on
# rpm-ostree it takes effect on the next boot into the layered deployment).
sysctl -p %{_prefix}/lib/sysctl.d/99-slipstream-client-net.conf >/dev/null 2>&1 || :
# Register the slipstream:// scheme handler the .desktop entry declares (deb and arch do the
# same in their own scriptlets)  -  without this, xdg-open and browser prompts have no idea the
# client claims those links.
update-desktop-database %{_datadir}/applications >/dev/null 2>&1 || :

%if %{with host}
%post
# The (empty) opt-in group for web-console-triggered updates  -  nobody is auto-added.
getent group slipstream-update >/dev/null 2>&1 || groupadd --system slipstream-update 2>/dev/null || :
# Reload udev so /dev/uinput picks up the new rule without a reboot (best-effort).
udevadm control --reload-rules 2>/dev/null || :
udevadm trigger --subsystem-match=misc 2>/dev/null || :
# Apply the UDP socket-buffer tuning (also auto-applied at boot by systemd-sysctl; on rpm-ostree
# it takes effect on the next boot into the layered deployment).
sysctl -p %{_prefix}/lib/sysctl.d/99-slipstream-net.conf >/dev/null 2>&1 || :
echo "slipstream installed. Add yourself to the 'input' group (sudo usermod -aG input \$USER)"
echo "then enable the host: systemctl --user enable --now slipstream-host"
echo "Config: cp %{_datadir}/%{name}/host.env.bazzite ~/.config/slipstream/host.env"
# Fedora/RHEL run firewalld by default  -  point the way to the installed service definitions.
if command -v firewall-cmd >/dev/null 2>&1; then
    echo "Firewall (firewalld): sudo firewall-cmd --reload &&"
    echo "    sudo firewall-cmd --permanent --add-service=slipstream-gamestream && sudo firewall-cmd --reload"
    echo "    (use slipstream-native for the native-only host)"
fi
# Conflicting Moonlight-compatible host (Sunshine/Apollo/...): reuse the host's own detector so the
# warning stays in one place. Exit 1 = something found; never fail the install on it.
if command -v slipstream-host >/dev/null 2>&1; then
    if ! conflict="$(slipstream-host detect-conflicts 2>/dev/null)"; then
        echo ""
        echo "$conflict"
    fi
fi
%endif

%if %{with web}
%post web
echo "slipstream-web installed. Enable the console for your user:"
echo "    systemctl --user enable --now slipstream-web"
echo "A login password is generated on first start  -  read it with:"
echo "    journalctl --user -u slipstream-web-init | sed -n 's/.*password generated: //p'"
echo "Then open https://<host-ip>:47992"
%endif

%if %{with scripting}
%post scripting
echo "slipstream-scripting installed. It runs your automation  -  add scripts to"
echo "    ~/.config/slipstream/scripts/  (loose .ts/.js files)"
echo "or install plugins into ~/.config/slipstream/plugins/ (bun add slipstream-plugin-<name>),"
echo "then enable the runner: systemctl --user enable --now slipstream-scripting"
%endif

%changelog
* Mon Dec 7 2026 slipstream <packages@unom.io> - 0.25.0-1
- Windows install for the host and web console, opt-in adaptive bitrate, NixOS host unit options, Windows host icons, and fixes for KWin socket auth, GameStream FEC, admission, GPU inventory, and the web setup token.
* Fri Sep 25 2026 slipstream <packages@unom.io> - 0.24.0-1
- New Windows streaming host (WGC/DXGI capture, NVENC/D3D11 with openh264 fallback, WASAPI loopback, service and tray), web console polish, host hardening.
* Sat Aug 09 2026 slipstream <packages@unom.io> - 0.23.0-1
- Public release: packaged host, Decky plugin, Flatpak client, updated RPM layout.
* Fri Jul 17 2026 slipstream <packages@unom.io> - 0.0.1-3
- Add slipstream-scripting subpackage (plugin/script runner, --with scripting; bun-bundled Effect SDK).
* Mon Jun 15 2026 slipstream <packages@unom.io> - 0.0.1-2
- Add slipstream-web subpackage (management console, --with web; auto-wired to the host token).
* Wed Jun 10 2026 slipstream <packages@unom.io> - 0.0.1-1
- Initial RPM: slipstream-host + udev rule + systemd user unit + headless helpers.
