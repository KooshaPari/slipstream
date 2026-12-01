# winget manifest scaffolding (not for submission yet)

This directory holds the Windows Package Manager manifest set for the Slipstream Windows MSI.

Status: **scaffolding only**. The MSI does not exist yet. `packaging/msi/Slipstream.msi` is built by
the separate b2-msi lane. Do not submit these files to `microsoft/winget-pkgs` until every
placeholder below is replaced and `winget validate` passes cleanly.

## Identifier decision

`vindeckyy.Slipstream` is a **proposal**, not an existing identifier. The repo has no winget
identifier. The publisher segment follows the canonical upstream GitHub org in `Cargo.toml`
(`https://github.com/vindeckyy/slipstream`). Check the winget-pkgs repository for collisions before
submitting; if the publisher uses a different winget account, change this consistently in all three
files and in the directory layout.

## Files

- `vindeckyy.Slipstream.yaml`: version manifest, PackageVersion 0.24.0 from `Cargo.toml`.
- `vindeckyy.Slipstream.locale.en-US.yaml`: default locale. Publisher, package name, license, URLs
  and short description taken from `Cargo.toml`, `README.md` and `LICENSE-MIT`/`LICENSE-APACHE`.
- `vindeckyy.Slipstream.installer.yaml`: x64 MSI, machine scope (Program Files + machine PATH +
  Windows service), silent switches `/qn` and `/qb`.

MSI payload and shortcut names follow `msi-content-manifest.md`: `slipstream-host.exe`
(service-capable host), `slipstream-client.exe` (current client), `slipstream-tray.exe`,
`slipstream-web.cmd`, `bun\bun.exe`, `web\.output\...`, `slipstream.ico`.

## Placeholders that must be filled

1. `InstallerSha256` in `vindeckyy.Slipstream.installer.yaml`: currently
   `PLACEHOLDER_REPLACE_WITH_REAL_SHA256_AFTER_MSI_BUILD`, which `winget validate` must reject.
2. `ProductCode` in the same file: replace with the real WiX ProductCode GUID once the MSI is built.
3. `InstallerUrl`: currently the expected upstream release asset URL. Confirm the final release and
   asset name before submission.

## Exact hash-fill command

`winget hash` computes the SHA256 winget expects and takes a URL or local path. Once the MSI exists:

    winget hash "C:\Users\koosh\CodeProjects\slipstream\packaging\msi\Slipstream.msi"

Copy the 64-hex output into `InstallerSha256` in `vindeckyy.Slipstream.installer.yaml`, replacing the
placeholder. If `winget hash` is unavailable in a CI context, the equivalent local hash is:

    Get-FileHash -Algorithm SHA256 "C:\Users\koosh\CodeProjects\slipstream\packaging\msi\Slipstream.msi"

The `Hash` value from either command is the value winget expects (uppercase hexadecimal is accepted).

## Remaining work after the MSI builds

1. Build `packaging/msi/Slipstream.msi` in the b2-msi lane.
2. Fill `InstallerSha256` and `ProductCode` with real values; confirm `InstallerUrl`.
3. Re-run `winget validate packaging\winget`; it must pass with no placeholder-related failures.
4. Only then consider a submission to winget-pkgs. This lane does not submit anything.

## Verification status (2026-12-01)

The installer manifest matches the PUBLISHED v0.24.0 artifact exactly, checked rather than
assumed:

- `InstallerUrl` resolves: HEAD 200, Content-Length 9,199,616
- downloaded artifact sha256 = `10fde2cf674c2996f1433f41d0db7eb4599405c77eec5d4c8ce2edadf2ec8a33`,
  identical to the manifest
- its MSI Property table: ProductCode `{67178ECC-A769-4C4C-92A7-13E9A7B6397B}`,
  UpgradeCode `{6E8D3A28-9F1C-4A2B-8D3E-7C1F4A6B9E52}`, ProductVersion 0.24.0.0, all
  matching the manifest

`verify-manifest.ps1` in this directory re-checks that pair, so drift becomes detectable:

    .\verify-manifest.ps1                          # download InstallerUrl and compare
    .\verify-manifest.ps1 -MsiPath <file.msi>      # compare a local build
    .\verify-manifest.ps1 -Offline                 # manifest internal consistency only

Exit 0 means MANIFEST_MATCHES, exit 1 means DRIFT_DETECTED with the mismatched fields named.

### The published v0.24.0 MSI is now behind the tree

Do NOT submit this manifest pointing at v0.24.0 unchanged. The published 9,199,616-byte MSI
predates two fixes:

- the Windows session client was linked WINDOWS_CUI, so it opened a console window
  (fixed in feat/per-binary-icons 90e9f945)
- the payload carried an unreferenced duplicate binary and an older build generation
  (fixed in b2-msi 7a039562 and 3ad44bf7)

A current build produces 9,404,416 bytes, sha256
`a19f4cdff4ee1af4ff9939f84bd99bd7aaff6efb0d63b6eb7fe8e6288cd5a204`, ProductCode
`{E0A18378-5B92-418F-8A2E-21A634911485}`. Running `verify-manifest.ps1` against it correctly
reports DRIFT_DETECTED.

Sequence for a submission:

1. Cut a release containing the current MSI.
2. Point `InstallerUrl` at that release asset.
3. Replace `InstallerSha256` and `ProductCode` from that exact artifact.
4. `.\verify-manifest.ps1` must print MANIFEST_MATCHES.
5. Only then submit.
