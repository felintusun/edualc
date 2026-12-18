# Releasing Warte

A release is a signed tag `v<version>` on main. You make it on your machine with
[cargo-release](https://github.com/crate-ci/cargo-release) and
[git-cliff](https://git-cliff.org); `.github/workflows/release.yml` builds the packages from it
into a draft release, and you publish that.

1. On main, with a clean tree, see what would happen, then do it:

   ```sh
   cargo release 0.2.0
   cargo release 0.2.0 --execute
   ```

   This sets the version of every crate, puts the release with today's date first in
   `dist/releases.json`, writes the files generated from it, adds the commits since the last tag to
   `CHANGELOG.md`, and makes one signed commit, "Release 0.2.0", and the signed tag `v0.2.0`.
   Nothing is pushed. The changelog sorts the commits into Features, Fixes, Performance,
   Packaging and CI, and Internal by the words of their titles (`cliff.toml`); read the section
   before `--execute` with `git cliff --unreleased --tag v0.2.0`.

2. Push main and the tag: `git push origin main v0.2.0`. The release workflow checks that the tag
   is signed by a key in `.github/allowed_signers`, builds and tests the packages, and drafts the
   release with them, their `SHA256SUMS`, and the release's section of `CHANGELOG.md` without
   Internal as its text.

3. Once the tag is pushed, `just release-checksum` puts the source tarball's checksum into
   `dist/releases.json` and writes the AUR's `dist/aur/warte/PKGBUILD`.

4. Once the draft is built, `just windows-checksum` puts the Windows zip's checksum into
   `dist/releases.json` and writes the Scoop manifest, `bucket/warte.json`.

5. Read the draft, publish it, then commit and push what steps 3 and 4 changed. With the manifest
   on main, `scoop bucket add warte https://github.com/felintusun/warte` and `scoop install warte`
   install the release on Windows, for the user alone; so does the release's `-setup.exe`,
   without Scoop.

You can build the Windows installer from a Windows build in `target/release` with
`just package installer`. It runs Inno Setup under Wine in a podman container, from the `wine`
stage of `ci/Containerfile`, which it builds the first time.

The Windows binaries and installer are not yet Authenticode-signed, so SmartScreen warns on
download. When you add a signing certificate later, sign `warten.exe` and `wartend.exe` before
packaging, enable `SignedUninstaller=yes`, and configure `SignTool` in `dist/formats.ncl`.
