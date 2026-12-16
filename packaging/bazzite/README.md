# Setting up slipstream on Bazzite

A step-by-step setup guide for running the **slipstream** low-latency streaming host on
**Bazzite** (the immutable, Fedora-Atomic gaming distro). Everything below is grounded in this
repo's packaging and ops files; where something is **not yet published or not in the repo**, it's
flagged explicitly. For the higher-level packaging rationale ("why not Flatpak", the build), see
[`../README.md`](../README.md).

> **What you get on Bazzite:** it already ships the three things slipstream normally has to fight
> for - **gamescope**, **PipeWire/WirePlumber**, and (on the `-nvidia` images) the **NVIDIA driver
> with NVENC/EGL**. The only genuinely new runtime bits slipstream adds are `ffmpeg-libs` (with
> NVENC, from RPM Fusion **nonfree**), `opus`, and `libei`.
> Source: `packaging/README.md`, `packaging/rpm/slipstream.spec`.

> **COPR note (Path C only).** No public COPR is assumed. Use a local RPM from
> `../rpm/README.md` or a GitHub Release asset when one is attached. Paths A (sysext) and B
> (bootc) do not involve COPR.

---

## 1. Choose an install path

There are three paths on Bazzite, driven by different files in `packaging/`:

| Path | Driven by | What it does | Best for |
|---|---|---|---|
| **A - systemd-sysext** | `packaging/bazzite/slipstream-sysext.sh` + `build-sysext.sh` | Overlays the host onto `/usr` as a system extension, with no layering or reboot | Operators with a local image or configured feed |
| **B - bootc / OCI image** | `packaging/bootc/Containerfile` | Bakes slipstream into a `FROM bazzite-nvidia` image once; you `bootc switch` any number of hosts onto it | Fleets, reproducible appliances, no per-host drift |
| **C - rpm-ostree layering** (legacy) | `packaging/rpm/` + a local RPM | Layers the `slipstream` RPM onto your deployment with `rpm-ostree install` | Only if you specifically want the RPM database to own the files |

**Why A over C:** the Bazzite docs treat layering as a last resort - every layered package makes
every OS update slower and can **block upgrades entirely** until removed. A sysext never enters an
rpm-ostree transaction: it merges/unmerges at runtime, survives OS updates, and updating slipstream
is one command with **no reboot** (layering needs one per update). It's the mechanism the Fedora
Atomic maintainers ship via [fedora-sysexts](https://fedora-sysexts.github.io/). All paths require
the **same first-run setup** (sections 3-6).

### Path A - systemd-sysext

Run on the Bazzite host:

```sh
# One-time bootstrap; afterwards the tool is on PATH as `slipstream-sysext` (it ships inside
# the image).
curl -fsSLO https://raw.githubusercontent.com/vindeckyy/slipstream/main/packaging/bazzite/slipstream-sysext.sh

# Install a locally built image:
sudo bash slipstream-sysext.sh install --from-file ./slipstream.raw

# Or install from a feed you run yourself (replace the registry URL):
sudo env SLIPSTREAM_SYSEXT_REGISTRY=https://your-host.example/slipstream-sysext \
  bash slipstream-sysext.sh install
```

This installs from a configured sysext feed (host + tray + **web console**, SHA-256-verified
against a signed manifest) or from a locally built image. It writes
`/var/lib/extensions/slipstream.raw`, merges it, and immediately applies what the
RPM scriptlets would have (udev reload, sysctl) plus the two `/etc` files a sysext can't carry
(the gamescope-session drop-in and the tray autostart entry, staged under
`/usr/share/slipstream/etc/`). No reboot at any point. Day-2:

```sh
sudo slipstream-sysext update --from-file ./slipstream.raw  # merge a newer local build
sudo env SLIPSTREAM_SYSEXT_REGISTRY=https://packages.example.com/slipstream-sysext \
  slipstream-sysext update      # fetch from a configured feed
sudo slipstream-sysext status    # merged?, installed vs latest, channel/feed
sudo slipstream-sysext remove    # unmerge + delete; ~/.config/slipstream is left alone
```

Details worth knowing:

- **The feed is signed.** Each feed carries `SHA256SUMS` plus a detached OpenPGP signature
  `SHA256SUMS.asc` from the feed signing key (fingerprint baked into the script) - the same key that can sign RPMs.
  `slipstream-sysext` verifies that signature, with the public key baked into the script, *before*
  it believes the manifest, and refuses a feed it can't verify. The checksums alone never proved
  authorship: they sit on the same registry as the images they describe, so whatever could replace
  an image could replace its checksum in the same breath. If you are on a feed published before
  signing existed, it is sealed on the next publish to that Fedora major; to install from it
  meanwhile - accepting that the image is unauthenticated - set `SLIPSTREAM_SYSEXT_ALLOW_UNSIGNED=1`.
- The image embeds `ID=fedora` + `VERSION_ID` (matched through Bazzite's `ID_LIKE`), so after a
  **major Bazzite rebase** (F43 → F44) the old image is **refused** instead of merging
  soname-broken binaries - `slipstream-sysext update` then fetches the image built for the new
  base. An operator-managed feed must provide an image for each supported Fedora major.
- SELinux labels are baked into the image at build time (squashfs pseudo-xattrs computed from
  the targeted policy) - without them udev couldn't read the gamepad rule under enforcing.
  Validated live on Bazzite 43.
- **Migrating from layering (path C):** install the sysext (it shadows the layered copy at
  once), then `sudo rpm-ostree uninstall slipstream slipstream-web && systemctl reboot`.

### Path B - bootc image (`FROM bazzite-nvidia`)

The image is built **off-host** (on any machine with `podman`) from
`packaging/bootc/Containerfile`, which bases on `ghcr.io/ublue-os/bazzite-nvidia:stable`
(override with `--build-arg BASE_IMAGE=...`), enables RPM Fusion free + nonfree, and installs the host
**and the web console** from an RPM feed you configure (`--build-arg SLIPSTREAM_RPM_GROUP=...`). Point
it at a local RPM mirror or bake packages into the image build context - there is no public Slipstream
RPM registry. COPR alone is not enough for the console (no `bun` in mock).

```sh
# Build + push (run from the repo root, on your builder machine):
podman build -t ghcr.io/<you>/bazzite-slipstream -f packaging/bootc/Containerfile .
podman push  ghcr.io/<you>/bazzite-slipstream

# On each target Bazzite host:
sudo bootc switch ghcr.io/<you>/bazzite-slipstream && systemctl reboot
```

> ⚠️ Path B needs an RPM feed (or local packages) that includes `slipstream` + `slipstream-web`.
> Build those with `packaging/rpm/` (CI: `GitHub Actions` when publishing is wired).
> Prefer `gpgcheck=1` as in `packaging/rpm/README.md`.

### Path C - rpm-ostree layering (legacy)

Run on the Bazzite host. (Commands verbatim from `packaging/README.md`.)

```sh
# 1. RPM Fusion (free + nonfree) - provides the NVENC-capable ffmpeg-libs.
#    Usually already enabled on Bazzite; harmless to re-run.
rpm-ostree install \
  https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-$(rpm -E %fedora).noarch.rpm \
  https://mirrors.rpmfusion.org/nonfree/fedora/rpmfusion-nonfree-release-$(rpm -E %fedora).noarch.rpm

# 2. Build or download the host and web RPMs, then layer the local files.
rpm-ostree install ./slipstream-*.rpm ./slipstream-web-*.rpm
systemctl reboot
```

> The **reboot is mandatory** - `rpm-ostree install` stages a new deployment that only takes
> effect on the next boot. This is normal atomic-distro behavior, not a slipstream quirk.

#### Updating a Path-C host - `rpm-ostree upgrade` is NOT enough

> ⚠️ **`rpm-ostree upgrade` will not update slipstream on its own.** `upgrade` bumps the **base
> image** and only re-resolves *layered* packages **when the base changes**. A Bazzite base can
> sit frozen for months (a pinned `:stable` tag, a paused rebase), so `rpm-ostree upgrade` keeps
> reporting *"No updates available"* and your layered `slipstream` stays put even after new RPMs
> land in the repo. (Diagnose: `rpm-ostree status` shows the base `Version:` unchanged, while
> `dnf -q repoquery --upgrades slipstream` lists newer builds.)

To actually pull a newer host on a static base, force rpm-ostree to re-resolve just the slipstream
layer - remove + re-add the same names in one transaction:

```sh
sudo rpm-ostree refresh-md --force
sudo rpm-ostree update \
  --uninstall slipstream --uninstall slipstream-web \
  --install   slipstream --install   slipstream-web
systemctl reboot
```

Or just run the helper, which detects what's layered and does the above. The `slipstream` RPM
installs it, so on a layered box it's already there - no checkout needed (it's the same command the
web console's update hint prints):

```sh
sudo /usr/share/slipstream/update-slipstream.sh          # stage; reboot when ready
sudo /usr/share/slipstream/update-slipstream.sh --reboot # stage + reboot now
```

From a repo checkout (e.g. before the first install, or to run a newer helper than the layered RPM
carries) the same script runs directly - it only shells out to `rpm-ostree`/`rpm`/`systemctl`:

```sh
sudo bash packaging/bazzite/update-slipstream.sh --reboot
```

> **Channel gotcha:** the re-resolve picks the highest version across **every enabled**
> `/etc/yum.repos.d/slipstream*.repo`. If `slipstream-canary.repo` is enabled alongside the stable
> `slipstream.repo`, canary's `<next-minor>.0-0.ciN` **outranks** the stable `X.Y.Z-1` and the box
> silently tracks canary. Enable exactly one channel - set `enabled=0` in the other repo file.

---

## 2. Prerequisites - what Bazzite gives you vs. what you must still do

**Already satisfied on Bazzite (`-nvidia` images):**

- NVIDIA driver: `libnvidia-encode` (NVENC) + `libEGL_nvidia` for the zero-copy path.
- `gamescope` - the default compositor backend slipstream uses on Bazzite.
- PipeWire + WirePlumber - the capture/audio graph.

**You must still do (covered below):**

1. **Reboot** after layering / rebasing (section 1).
2. **Join the `input` group** and ensure the **udev rule** is installed (section 3) - required for
   virtual gamepads / DualSense.
3. **Place `host.env`** and **enable the systemd user service** (sections 4-5).
4. **Open firewall ports** (section 6).

RPM Fusion's `ffmpeg-libs` is a **weak dependency** (`Recommends:` in the spec) - the package
installs without it, but **NVENC encoding will fail at runtime** if it's missing. The RPM Fusion
step in section 1 covers this.

---

## 3. udev rule + the `input` group

slipstream creates **virtual X-Box-360 gamepads** via `/dev/uinput` and **virtual DualSense** pads
via `/dev/uhid` (kernel `hid-playstation` driver - LEDs, adaptive triggers, touchpad, gyro). The
udev rule grants the `input` group access to both nodes.

The RPM **already installs** the rule to `/usr/lib/udev/rules.d/60-slipstream.rules` and its `%post`
reloads udev. So on a packaged install (Path A or B) **you only need to join the `input` group**:

```sh
ujust add-user-to-input-group     # then LOG OUT and back in (or reboot)
```

> ⚠️ **On Bazzite use `ujust add-user-to-input-group`, NOT `sudo usermod -aG input $USER`.** Bazzite
> is an atomic (rpm-ostree) OS where `/etc/group` is managed declaratively - a plain `usermod` either
> doesn't stick or gets reverted on the next update. The `ujust` recipe edits the group the
> immutable-OS-correct way (and reloads udev). (`ujust` ships with Bazzite; `ujust --list` shows all
> recipes.)

> 🔁 **The group change does not apply to your current login session** - you must re-login (or
> reboot). Until then, gamepad creation fails with a permission error on `/dev/uinput`. This is the
> single most common "why don't my gamepads work" gotcha.

If you installed from a tarball/source instead of the RPM (so the rule isn't in place), install it
manually - the exact commands from the rule file's header (`scripts/60-slipstream.rules`):

```sh
sudo cp scripts/60-slipstream.rules /etc/udev/rules.d/
ujust add-user-to-input-group      # NOT `usermod` on Bazzite (see the note above); then re-login
sudo udevadm control --reload-rules && sudo udevadm trigger
```

The core rule contents, for reference (the full file additionally grants the `input` group access
to the vhci attach files and to the hidraw nodes of the virtual pads the host creates - Steam/SDL
need hidraw to send a DualSense's adaptive-trigger/lightbar feedback and reliable rumble):

```
KERNEL=="uinput", SUBSYSTEM=="misc", OPTIONS+="static_node=uinput", GROUP="input", MODE="0660", TAG+="uaccess"
KERNEL=="uhid",   SUBSYSTEM=="misc", OPTIONS+="static_node=uhid",   GROUP="input", MODE="0660", TAG+="uaccess"
KERNEL=="hidraw*", KERNELS=="*054C:0CE6*", GROUP="input", MODE="0660", TAG+="uaccess"   # + 0DF2/09CC/2009/1205/1102
```

---

## 4. Configure `host.env`

The systemd user unit reads its environment from **`~/.config/slipstream/host.env`**
(`EnvironmentFile=-%h/.config/slipstream/host.env` in `scripts/slipstream-host.service` - the `-`
makes it optional, since no package creates the file; absent just means every knob at its default).
The RPM ships a Bazzite-tuned template at `/usr/share/slipstream/host.env.bazzite`. Copy it into
place:

```sh
mkdir -p ~/.config/slipstream
cp /usr/share/slipstream/host.env.bazzite ~/.config/slipstream/host.env
# then edit ~/.config/slipstream/host.env
```

The Bazzite template (`packaging/bazzite/host.env`) contains:

```sh
SLIPSTREAM_VIDEO_SOURCE=virtual

# GPU zero-copy capture (dmabuf -> CUDA -> NVENC) is ON by default and auto-falls back to CPU if
# unavailable. No need to set it. Set to 0 only to force the CPU path.
# SLIPSTREAM_ZEROCOPY=0

#RUST_LOG=info

# Gaming Mode = ATTACH: the box owns its gamescope session; the host captures + follows it.
SLIPSTREAM_GAMESCOPE_ATTACH=1
```

**What each knob means and why these are the Bazzite defaults:**

| Knob | Value | Meaning |
|---|---|---|
| *(no compositor / no anchors)* | - | The host **auto-detects** the live session per connect (Gaming Mode gamescope vs the KDE desktop) and follows switches mid-stream; a `systemctl --user` service inherits the right `XDG_RUNTIME_DIR` and the host derives the bus itself. Pinning `SLIPSTREAM_COMPOSITOR` or hardcoding uid-1000 anchors only breaks this - leave them out. |
| `SLIPSTREAM_VIDEO_SOURCE` | `virtual` | Create a per-client virtual output at the client's exact WxH@Hz (the flagship "native resolution, no scaling" mode), vs. `portal` which captures an existing monitor. |
| `SLIPSTREAM_GAMESCOPE_ATTACH` | `1` | Gaming Mode model: the **box** owns its gamescope session; the host attaches to whatever's live and never tears it down. Swap for `SLIPSTREAM_GAMESCOPE_MANAGED=1` to have the host relaunch the gaming session headless at the **client's** exact mode instead (see the template's comments). |
| `SLIPSTREAM_ZEROCOPY` | `on` *(default)* | GPU zero-copy capture (dmabuf → CUDA → NVENC), on by default. Falls back to CPU automatically if unavailable; set `0` to force the CPU path. |
| `RUST_LOG` | (commented) | Uncomment `RUST_LOG=info` for verbose logs while debugging. |

**Optional - a real DualSense for clients holding one:** add `SLIPSTREAM_GAMEPAD=dualsense` to present
games a virtual Sony DualSense (lightbar, adaptive triggers, touchpad, motion) instead of the
default X-Box-360 pad. The feedback flows back to a real DualSense on the client.

**The Plasma desktop needs no extra config:** the same auto-detection streams the KDE Desktop
session whenever that's what's live - no compositor pin, no `WAYLAND_DISPLAY` /
`XDG_CURRENT_DESKTOP` (the host retargets those per connect). The full knob list (FEC %, per-stage
timing, etc.) is in `scripts/host.env.example` / `/usr/share/slipstream/host.env.example`.

> Auto-detection is what makes Bazzite the easy path: the host follows the box between Gaming Mode
> and the Desktop - even mid-stream - with a one-line config. You don't need any of the
> headless-KDE bring-up scripts (`scripts/headless/run-headless-kde.sh`) on Bazzite.

---

## 5. Enable and start the service

slipstream runs as a **systemd `--user` service** (not root) - it needs your graphical/user
session's PipeWire and D-Bus. The unit (`scripts/slipstream-host.service`) is installed by the RPM
into the user unit directory.

```sh
systemctl --user daemon-reload
systemctl --user enable --now slipstream-host
# Management web console (pairing + status), if you installed slipstream-web (it ships in local
# RPMs / the sysext / bootc image when built with web; COPR cannot build it; see ../rpm/README.md).
# Choose a login password in the browser on first visit:
systemctl --user enable --now slipstream-web
# then open https://<host-ip>:47992
```

Check health and logs:

```sh
systemctl --user status slipstream-host
journalctl --user -u slipstream-host -f
```

> **What `serve` actually starts.** The bundled unit's `ExecStart` runs `slipstream-host serve
> --gamestream`, so out of the box you get the **unified host**: the native `slipstream/1` (QUIC) plane
> - always on in `serve` - **plus** the GameStream/Moonlight-compat planes (mDNS discovery, pairing,
> RTSP, the fixed GameStream ports) and the management REST API on 47990. The `--gamestream` flag is
> what adds the Moonlight surface; GameStream pairs over plain HTTP and its legacy encryption is weaker
> than the native plane's (security-review #5/#9), so it's **opt-in and trusted-LAN only**. For a
> **secure native-only host**, drop `--gamestream` from the unit's `ExecStart` (bare `serve`) - native
> clients still work; only stock Moonlight stops.
> (Source: `crates/slipstream-host/src/main.rs` - `serve` runs the native plane + mgmt; `--gamestream`
> adds `gamestream::serve`.)

> **Unit caveat:** `scripts/slipstream-host.service` declares only `After=pipewire.service` and (in
> the upstream/dev layout) assumes the binary at `%h/slipstream/target/release/slipstream-host`. The
> **RPM-installed** binary lives at `/usr/bin/slipstream-host`. If `systemctl --user cat
> slipstream-host` shows `ExecStart` pointing at a missing path in your home dir, drop an override
> (`systemctl --user edit slipstream-host`) setting `ExecStart=/usr/bin/slipstream-host serve
> --gamestream` (or bare `serve` for a secure native-only host).

---

## 6. Firewall

Bazzite runs **firewalld**, so the ports must be opened. The `slipstream-host` package installs
firewalld **service definitions** (`/usr/lib/firewalld/services/slipstream-gamestream.xml` and
`slipstream-native.xml`), so enabling is one command - reload first so firewalld picks up the
definition, add the service, reload to apply:

```sh
sudo firewall-cmd --reload
sudo firewall-cmd --permanent --add-service=slipstream-gamestream   # Moonlight/GameStream host
#                              --add-service=slipstream-native       # ...or the native-only host
sudo firewall-cmd --reload
```

`slipstream-gamestream` opens the fixed Moonlight ports + mDNS; `slipstream-native` opens the QUIC
control port (UDP 9777) + mDNS + the mgmt/library API (TCP 47990, HTTPS + mTLS). Enable both if the
host runs `serve --gamestream` (both planes). The
per-port breakdown below is for reference (or for opening ports by hand); the ports are the code
constants (`crates/slipstream-host/src/protocol/gamestream/mod.rs`, `crates/slipstream-host/src/mgmt.rs`).

**GameStream / Moonlight ports** (fixed; Moonlight derives them from the HTTP base). These only apply
when the host runs `serve --gamestream` (the bundled unit's default); on a bare-`serve` native-only
host you don't open them:

| Port | Proto | Purpose |
|---|---|---|
| 47984 | TCP | HTTPS nvhttp (paired, mutual-TLS) |
| 47989 | TCP | HTTP nvhttp (`/serverinfo`, `/pair` PIN flow) |
| 48010 | TCP | RTSP handshake |
| 47998 | UDP | Video RTP (+ FEC) |
| 47999 | UDP | ENet control stream + remote input |
| 48000 | UDP | Audio (Opus) |
| 5353  | UDP | mDNS - so Moonlight auto-discovers the host (`_nvstream._tcp.local.`) |

**Management REST API:** **TCP 47990** (HTTPS + mTLS) - `serve` **binds it to all interfaces by
default** so paired clients can browse the game library over the LAN; the `slipstream-native` profile
(above) opens it, or open it by hand with `firewall-cmd --add-port=47990/tcp`. Off-loopback it serves
only read-only status/library to a paired client cert; every admin action stays loopback-only. Pass
`--mgmt-bind 127.0.0.1:47990` to keep it loopback-only instead.

To open the GameStream ports by hand instead of the service (equivalent):

```sh
sudo firewall-cmd --permanent --add-port=47984/tcp \
                  --add-port=47989/tcp \
                  --add-port=48010/tcp
sudo firewall-cmd --permanent --add-port=47998/udp \
                  --add-port=47999/udp \
                  --add-port=48000/udp \
                  --add-port=5353/udp
sudo firewall-cmd --reload
```

**If you also run the native `slipstream/1` host** (`slipstream-host slipstream1-host`, not started by the
default unit):

- **QUIC control plane: UDP 9777** (default `--port`; change with `--port N`).
- **Data plane: a separate UDP port** - by default *random* (`0.0.0.0:0`), so there is **no fixed
  port to open**. Video flows host → client, but the client sends the first packet (a hole-punch): if
  firewalld drops it, the host waits ~2.5 s and falls back to the client-reported address and streams
  anyway, so you normally **leave the data port closed**. To skip that ~2.5 s fallback, pin it with
  `serve --data-port <PORT>` (or `SLIPSTREAM_DATA_PORT`) and open exactly that one port with
  `firewall-cmd --add-port=<PORT>/udp`. A fixed port serves one session at a time (concurrent ones
  fall back to random + hole-punch) and streams to the client's reported address (flat LAN /
  non-remapping forward only).

```sh
# Only if you run `slipstream1-host`:
sudo firewall-cmd --permanent --add-port=9777/udp && sudo firewall-cmd --reload
```

---

## 6.5 Desktop (KDE) mode - stream the desktop at the client's resolution (optional)

The host **auto-detects** the live session per connect: in **Steam Gaming Mode** it attaches to the
running gamescope (no setup); switch the box to the **KDE Desktop** and it drives a KWin *virtual
output at the connecting client's exact resolution* (no TV-stretch, churn-free). The Desktop path
needs one one-shot setup the first time, because a normal KDE login withholds two things the
headless host needs - the privileged `zkde_screencast` virtual-output protocol, and an
auto-approved RemoteDesktop input grant:

```sh
bash /usr/share/slipstream/bazzite/kde-desktop-setup.sh
# then log out + back into the KDE Desktop session once (or reboot) so KWin restarts with the flag
```

That writes `~/.config/environment.d/10-slipstream-kwin.conf`
(`KWIN_WAYLAND_NO_PERMISSION_CHECKS=1`) and seeds the `kde-authorized` RemoteDesktop grant into
`~/.local/share/flatpak/db/`. Gaming Mode is unaffected. To connect from Desktop Mode, switch to it
(Steam → Power → Switch to Desktop), then connect the client; switching **mid-stream** requires a
reconnect (the host resolves the backend per connect).

---

## 7. Verify it's working

**1. Watch the startup log:**

```sh
journalctl --user -u slipstream-host -f
```

A healthy `serve` startup logs the `slipstream-host (slipstream_core ABI v...)` banner, then `mDNS
advertising`, and an RTSP listening line on port 48010. No NVENC/EGL errors on the first connection.

**2. Pair a stock Moonlight client (recommended first test):**

- Open Moonlight on your phone/PC on the **same LAN** - the host should appear automatically (mDNS).
- Select it; Moonlight shows a 4-digit PIN. The host completes the GameStream pairing handshake (it
  persists across restarts).
- Launch the app - you should get video at your client's native resolution/refresh, with the nested
  `steam -gamepadui` (or whatever `SLIPSTREAM_GAMESCOPE_APP` you set) running inside gamescope.

**3. (Optional) native slipstream/1 client** - only if you're running the separate `slipstream1-host`. The
repo's reference client is `slipstream-probe`, e.g. `slipstream-probe --mode 1280x720x120 --out
/tmp/a.h265` (add `--pin HEX` for PIN pairing). This is a headless/decode-to-file reference, not a
desktop viewer.

---

## 8. Troubleshooting (grounded in the repo's real gotchas)

- **Gamepads don't appear / permission denied on `/dev/uinput` or `/dev/uhid`.** Either you haven't
  joined the `input` group, or you haven't re-logged-in since. On Bazzite join it with
  `ujust add-user-to-input-group` (a plain `sudo usermod -aG input` doesn't stick on an atomic OS -
  see section 3), then log out and back in (or reboot): group membership only takes effect on a new
  session. The host log makes this unambiguous - it prints `virtual gamepad created` /
  `virtual DualSense created` on success, or `... creation failed - controller input disabled` when
  the device node isn't writable. (`scripts/60-slipstream.rules`, `packaging/README.md`.)

- **No video / NVENC fails to encode.** RPM Fusion's `ffmpeg-libs` (with NVENC) is missing - it's a
  weak dependency, so the package installed without it. Re-run the RPM Fusion step in section 1.
  (`packaging/rpm/slipstream.spec`: `Recommends: ffmpeg-libs`.)

- **gamescope session won't come up / capture deadlocks.** slipstream needs **gamescope ≥ 3.16.22** -
  older versions (e.g. the broken 3.16.20 some bases shipped) **deadlock on PipeWire ≥ 1.6**, and a
  wedged capture link can head-block the whole PipeWire daemon system-wide. Check with `gamescope
  --version`. Bazzite tracks recent gamescope, but verify if you hit hangs. (Project notes.)

- **NVENC/EGL silently stops working after a system update.** slipstream's reference box uses the
  NVIDIA **open** kernel module, and a kernel update can silently drop it. On Bazzite the NVIDIA
  stack is image-managed (`bazzite-nvidia`), so this is **far less likely** - but if NVENC dies right
  after an `rpm-ostree`/`bootc` update, confirm the NVIDIA driver still loads (`nvidia-smi`) before
  blaming slipstream.

- **Zero-copy falls back to CPU.** The zero-copy path (on by default) needs working EGL/CUDA from the
  NVIDIA driver. The code falls back to CPU automatically; check the log for the fallback line and
  verify the `-nvidia` image / driver is healthy.

- **Session anchors in `host.env`.** The template no longer sets `XDG_RUNTIME_DIR` /
  `DBUS_SESSION_BUS_ADDRESS` - a `systemctl --user` service inherits the right values. If an older
  config hardcodes them with the wrong uid (`/run/user/1000` when `id -u` isn't 1000), the host
  points at another user's PipeWire/D-Bus and everything fails (`pw audio connect ... Creation
  failed`, no capture). Delete both lines, or fix the uid.

- **Service `ExecStart` points at a missing path in `$HOME`.** The dev unit references
  `%h/slipstream/target/release/...`. The RPM binary is `/usr/bin/slipstream-host`. Override
  `ExecStart=/usr/bin/slipstream-host serve --gamestream` (or bare `serve` for native-only) if needed
  (section 5).

- **Moonlight can't see the host.** Ensure UDP 5353 (mDNS) and the GameStream ports are open
  (section 6) and client + host are on the same L2 LAN segment.

---

## Appendix - if the COPR isn't published yet

The COPR (`enricobuehler/slipstream`) is **operator-run and may not be live**. If `rpm-ostree install
slipstream` can't find the package, build the RPM yourself on a **Fedora** machine/toolbox (not
Debian/Ubuntu - the host links system FFmpeg/PipeWire and won't build there), per
`packaging/README.md`:

```sh
git archive --format=tar.gz --prefix=slipstream-0.25.0/ \
  -o ~/rpmbuild/SOURCES/slipstream-0.25.0.tar.gz HEAD    # 0.25.0 = the spec's default version
rpmbuild -ba packaging/rpm/slipstream.spec    # needs the spec's BuildRequires + RPM Fusion
```

To publish the COPR for others (so `rpm-ostree install slipstream` / the bootc image work), follow
`packaging/copr/README.md` - create the project, point build-from-SCM at the repo with spec path
`packaging/rpm/slipstream.spec`, add RPM Fusion nonfree as an external repo, and select chroots
matching your Bazzite Fedora base (`rpm -E %fedora`).

---

### Accuracy flags

1. The COPR is **operator-run / not assumed published** - both install paths depend on it.
2. There is **no firewall script/doc in the repo** - the ports above are derived from the code.
3. The bundled systemd unit runs `serve --gamestream` - the native `slipstream/1` QUIC plane (always
   on) **plus** the GameStream/Moonlight planes. Drop `--gamestream` for a secure native-only host;
   `slipstream1-host` is a separate standalone native host, unmanaged by the unit.
4. The mgmt port (47990) **binds all interfaces by default** and is opened for paired clients by the
   `slipstream-native` profile (game-library browsing over mTLS); off-loopback it serves only read-only
   status/library and keeps admin loopback-only. `--mgmt-bind 127.0.0.1:47990` restores loopback-only.
