# winget manifest

The manifest for submitting inkpdf to winget
([microsoft/winget-pkgs](https://github.com/microsoft/winget-pkgs)), for
`winget install shiraayuki.inkpdf`. It points at the installer of a
GitHub release.

At a release, after the release is published:

1. Set `PackageVersion` in all three files, and in the installer file the
   `InstallerUrl` to the release's `inkpdf-setup-x86_64.exe` and
   `InstallerSha256` to its sum (from `SHA256SUMS.txt` of the release), and
   `ReleaseDate`.
2. Check them: `winget validate --manifest packaging/winget` on Windows,
   and install from them once: `winget install --manifest packaging/winget`.
3. Submit them, for example with
   [wingetcreate](https://github.com/microsoft/winget-create):
   `wingetcreate submit packaging/winget` (it opens the pull request to
   winget-pkgs). Later versions: `wingetcreate update shiraayuki.inkpdf
   --version <version> --urls <installer URL> --submit`.

The installer isn't signed: winget accepts that, though Windows'
SmartScreen warns on first start until the installer has a reputation.
