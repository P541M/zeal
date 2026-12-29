# Releasing Zeal

A release is made by the workflow [`release.yml`](../.github/workflows/release.yml) from a
tag `v<version>`. It ends in a **draft**: nothing is published until the repository owner
publishes it.

## Owner setup (only the repository owner can do this)

1. Create the key pair: `cargo run -p zeal-update --example release_tool -- keygen <new file outside the repository>`. Put the private key into the secret `ZEAL_UPDATE_SIGNING_KEY` of the environment `release`, the public key into the repository variable `ZEAL_UPDATE_PUBLIC_KEY`. Keep an offline copy: **after losing it, installed versions cannot update any more.**
2. Protect the environment `release` with a required reviewer, and tags `v*` with a rule.
3. Optional: code signing certificate as `WINDOWS_CERTIFICATE` (base64 PFX) and `WINDOWS_CERTIFICATE_PASSWORD`. Without it Windows SmartScreen warns about the installer.
4. Raise the version, push the tag, check the draft and publish it. No task of the plan does this.
5. Decide whether `updates.channel` becomes `stable` by default once a release exists.

## Steps of a release

1. Raise `version` under `[workspace.package]` in `Cargo.toml`, run `cargo build` so that
   `Cargo.lock` follows, and merge both.
2. Optional: start the workflow by hand (Actions, *Release*, *Run workflow*). It runs the
   checks and builds the files as workflow artifacts, and never creates a release.
3. Tag the merged commit and push the tag: `git tag v<version>`, then
   `git push origin v<version>`. The tag must equal the version of the workspace.
4. Approve the job *Sign and draft* when the environment `release` asks for it.
5. Test the draft (below), write its notes, and publish it. From then on
   `zeal update` offers it.

Without the signing key or the public key the workflow makes no manifest and no draft. The
built files are workflow artifacts, and the run shows a notice that says so.

## Files of a release

| File | Content |
| :--- | :--- |
| `zeal-<version>-x86_64-pc-windows-msvc.exe` | The program, which `zeal update` downloads |
| `zeal-<version>-setup.exe` | Installer for one user |
| `SHA256SUMS` | Hashes of the two programs |
| `release.json` | Signed list of the program with its size and hash |
| `release.json.sig` | Ed25519 signature of `release.json` |

Do not edit `release.json` or replace a file of a published release: installed copies
refuse anything that does not match the signature.

## Building the files on your computer

```powershell
./packaging/windows/build.ps1 -Version <version> -SkipInstaller
```

The files are in `target\release-files`. Without `-SkipInstaller` the script also needs
Inno Setup 6. A program built this way has no update key unless `ZEAL_UPDATE_PUBLIC_KEY`
is set during the build.

## Testing a draft

Download the files of the draft (only people with write access see it), best onto a
Windows user account or virtual machine without Zeal.

1. Compare `Get-FileHash` of both programs with `SHA256SUMS`.
   Before running either file, update Microsoft Defender security intelligence and
   [scan both final downloads](https://support.microsoft.com/en-us/windows/experience/scan-an-item-with-windows-security)
   with Microsoft Defender, including the standalone Zeal executable and the installer.
   Record the hashes, scan date, intelligence version and results in the draft.
   Keep the release unpublished if either scan is missing, fails or detects a threat.
   Repeat after any rebuild or signing change.
2. Check the signature:
   `cargo run -p zeal-update --example release_tool -- verify release.json release.json.sig <public key>`
3. Run the installer. No administrator prompt may appear. Open Zeal from the Start menu:
   one window, without a console window that stays.
4. In a new terminal, `zeal --version` shows the version.
5. Keep a window open with a running turn and run the installer again: it asks before it
   interrupts the work.
6. Uninstall. The program, the Start menu entry and the `PATH` entry are gone; settings,
   sessions and keys are still there.

### Windows 10 (1903+) & Windows 11 validation checklist

Run these checks on both **Windows 10 (1903+)** and **Windows 11** (`x86_64`):

- [ ] `zeal health` reports the expected Windows version/build, enforced capabilities (`process_tree_kill`, `resource_quotas`), default FS/network limitation notice, `NUL device in a container` status (`no` on Windows 10, `yes` on Windows 11), and experimental AppContainer notice.
- [ ] TUI (`zeal`) restores raw mode, alternate screen, mouse capture, and cursor visibility cleanly on normal quit (`Ctrl+C`) and daemon stop (`zeal daemon stop --force`).
- [ ] Cancelling a running shell/turn and stopping the daemon (`zeal daemon stop --force`) terminate spawned child and grandchild processes promptly (no orphaned background processes).
- [ ] Opening a workspace whose path contains spaces, `&`, Unicode characters, or nested files exceeding 260 characters works across shell commands, file browsing/reading, and owner-only state files.
- [ ] If testing experimental `app_container = true`: verify unsupported combinations (`read_only`, interactive terminal) fail closed with actionable remediation messages, profile folders are removed after exit, and `zeal sandbox revoke` restores recorded ACL grants cleanly.

`zeal update` reads only **published** releases, so a draft cannot be tested with it. After
publishing, run `zeal update --check` with the previous version, then `zeal update`.

## Lost or stolen key

Installed versions accept only the key that is built into them. With a new key pair, every
user has to install one version by hand, with the installer of the new release. After a
theft also remove releases that you did not make, replace the secret and the variable, and
say in the release notes that a manual installation is needed and why.

## Limits

- An update that is withheld cannot be noticed: the manifest has no expiry date.
- Packages exist for Windows on x86_64 only.
- The uninstaller is not code signed.
