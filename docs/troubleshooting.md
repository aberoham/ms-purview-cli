# Troubleshooting

This page covers installing and checking the `purview` binary, then signing
in, reading cases and downloading files. Entries for the write commands
(`ScopeUnverified`, `WriteOutcomeUnknown`, closing a case) are at the end.

## Which binary is running

```bash
command -v purview
purview version
```

`purview version` prints the version, the commit and the build target, for
example `purview 0.7.0 <commit> aarch64-apple-darwin`. A release build reports
the commit it was built from, and so does a build installed by
`contrib/install.sh` from a git checkout. Any other build from source reports
`unknown`, unless `PURVIEW_BUILD_COMMIT` was set when it was compiled.

If the version is not the one you installed, an older copy earlier on `PATH`
is running. Remove it, or put the Homebrew or `~/.local/bin` directory first.

## Check a downloaded archive

Every release publishes `checksums-sha256.txt` next to the archives. On macOS
or Linux:

```bash
shasum -a 256 -c checksums-sha256.txt --ignore-missing
```

Every archive also carries a build provenance attestation, which shows that
this repository's release workflow built it from the tagged commit. With the
GitHub CLI:

```bash
TAG=v<version>
gh attestation verify "purview-${TAG}-<target>.tar.gz" --repo aberoham/ms-purview-cli \
  --signer-workflow aberoham/ms-purview-cli/.github/workflows/release.yml \
  --source-ref "refs/tags/$TAG"
```

`--signer-workflow` requires the release workflow as the signer, and
`--source-ref` requires the build to come from that tag.

The README's Windows install steps show the same checksum check in
PowerShell.

## Check the macOS signature

Release binaries for macOS are Developer ID signed with the identifier
`com.aberoham.purview` and notarized by Apple:

```bash
b="$(realpath "$(command -v purview)")"
codesign --verify --strict --verbose=2 "$b"
codesign -dv "$b" 2>&1 | grep -E '^(Identifier|TeamIdentifier)='
codesign --verify --strict --check-notarization "$b"
```

A release shows `Identifier=com.aberoham.purview` and
`TeamIdentifier=2VLHJGU477`. The notarization check needs network access.

A copy downloaded with a browser carries the quarantine flag. Gatekeeper
then checks Apple's notarization ticket online the first time it runs,
because a bare binary cannot carry a stapled ticket. Without network access
that first run fails; run it again once the network is back. Homebrew
installs are not quarantined.

**Do not run `contrib/resign.sh` on a release binary.** It replaces the
Developer ID signature with a local one. The script refuses unless
`PURVIEW_RESIGN_RELEASE=1` is set.

## A source build on macOS

`cargo build` produces an ad-hoc-signed binary whose identity changes with
every build, so macOS treats each rebuild as a different program.
`contrib/resign.sh` signs it with a stable local certificate; the comment at
the top of the script explains how to create one in Keychain Access. It looks
for a certificate named `purview-cli-signer`, `entra-cli-signer` or
`teams-cli-signer`, or the name in `SIGN_IDENTITY`. The installer runs the
tests, builds, signs and installs `~/.local/bin/purview` in one step:

```bash
./contrib/install.sh
```

The installer records the checkout's commit, which `purview version` then
prints, followed by `-dirty` when the working tree has uncommitted changes.
Set `PURVIEW_BUILD_COMMIT` to record another value. A plain `cargo build`
with that variable unset or empty records none, and `purview version`
prints `unknown`.

A source build and a release have different signing identities, so macOS
treats them as different programs.

## Windows SmartScreen warning

The Windows binary is not code-signed. Microsoft Defender SmartScreen may warn
on the first run. Check the archive against `checksums-sha256.txt` first, then
select **More info** and **Run anyway**.

## Linux

The Linux archives hold a statically linked binary with no shared library
dependencies, so it runs on any distribution for its architecture. An
`Exec format error` means the archive is for the other architecture: use
`x86_64-unknown-linux-musl` on x86-64 and `aarch64-unknown-linux-musl` on
Arm64.

## Keychain or credential-store prompts after an upgrade

macOS asks for the keychain password, or to allow access, when a program it
does not recognise reads the `purview` keychain item. The release binaries
are signed with one stable identity, `com.aberoham.purview`, so an upgrade
from one release to the next reads the stored credential without a prompt.
A prompt after an upgrade means the binary changed identity:

- a source build replaced a release, or the other way round. They have
  different signing identities. A plain `cargo build` changes identity on
  every rebuild, so first sign the source build with `contrib/resign.sh`
  (see "A source build on macOS"), then choose **Always Allow** at the next
  prompt; the grant then lasts across rebuilds;
- a release binary was re-signed locally. Do not re-sign release binaries.

Windows Credential Manager and the Linux kernel keyring do not prompt per
program. If the stored credential cannot be read at all, sign in again with
`purview auth login`.

## The device code is refused by Conditional Access

A tenant can block the device code flow with a Conditional Access policy
for authentication flows (Docs). The sign-in page then refuses the code
after you enter it, and `auth login` fails with the identity platform's
error. Sign in in the browser on the same computer instead: run the same
`auth login` command again with `--browser` added. On a first sign-in that
means keeping `--client-id` and `--tenant-id` (and `--read-only`, if you
used it), because a sign-in that failed saved no registration:

```bash
purview auth login --browser --client-id <application-client-id> --tenant-id <tenant-id>
```

The browser flow needs a browser on the computer that runs `purview`,
because the sign-in returns to a loopback address. Over a remote shell,
ask the tenant administrator whether the policy can exclude the app
registration.

## 403 without the Purview role

`purview auth status` reports `purviewRole: denied` when Graph answers its
case read with HTTP 403. The likely cause is that the account holds no
eDiscovery role: it needs the eDiscovery Manager or eDiscovery
Administrator subgroup of the eDiscovery Manager role group, assigned in the
Microsoft Purview portal (Docs). That a missing role gives 403 has not been
observed yet (Assumption).

`purviewRole: unknown` means the read failed another way, such as a network
error or a Graph outage; `purview auth status --verbose` logs the
request on stderr.

## 401 or 403 on a download

`purview download` sends the download token, not the Graph token, to the
Purview download host. Two errors mean the token is missing or refused:

- **`DownloadNotConsented`**: the account has no download token, because the
  app has no consent for `eDiscovery.Download.Read` on the Purview eDiscovery
  app. Grant the consent (see `docs/auth.md`, "`AADSTS65001` and
  `AADSTS65002`"), then run `purview auth refresh`.
- **`DownloadRefused`** with status 401 or 403: the download service refused
  the token. The command stops there and exits 1; files after that one are
  not tried. Run `purview auth refresh` and run the download again. If it is
  refused again, check that the consent above exists and that the account
  holds an eDiscovery role. A Graph token sent to the download host is
  answered with 401 (Observed), so a tool or script that uses a Graph token
  there fails the same way.

A file whose details make it impossible to download (no name, no download
address, or a host the tool does not accept) is found before any file is
fetched. The command writes the other files, then exits 4 with
`FileNotDownloadable` for that one.

Either error, `DownloadNotConsented` or `DownloadRefused`, stops the
download with exit 1. Files already written stay recorded in
`manifest.json` in the output directory, and running the same command again
fetches only what is still missing. With `--overwrite` it fetches every file
again.

## 400 on a download: `DownloadLinkExpired`

The download service answered a file of an item report or an export,
created at least two weeks before or at a time Graph did not give, with
HTTP 400. In field use, such files were refused this way two to three
weeks after the operation, while newer ones downloaded (Observed; the
cut-off is not documented). The link has probably expired, though a 400
can have other causes.

Run the item report or export again (`purview report` or `purview export
create`) and download the new operation's files within about two weeks.
The command stops at the refused file and exits 1; files already written
stay recorded, as above.

A 400 on any other file, such as an estimate's, a report's made in the
last two weeks, or one that `report` or `export create` downloads in the same
run, is `DownloadBadRequest`, with no remedy named. Estimate files have
downloaded at every age seen (Observed); the cause of a 400 on one is not
known.

## `CrossOriginRedirect` on a download

The download service answered with a redirect whose target has a different
origin (scheme, host or port), or no origin the tool accepts. `purview`
follows redirects only within the origin that the operation named, so it
stopped before sending a request to that target, and the download token
never left that origin. No redirect has been
observed on a download (Observed). Why one would point elsewhere is not
known; a change in the service, or a proxy between you and it that
rewrites answers, are possible causes (Assumption).

To report it, give the `purview version` output, the error code, and, if
you know it, which part of the origin changed (scheme, host or port), with
the host replaced by a placeholder if it names your tenant or region. If the
error says `an address with no origin`, quote that phrase instead: the
redirect pointed to an address the tool cannot give an origin, such as one
that carries a user name. Do not paste download
addresses or `--verbose` output into a public issue: their paths encode the
case, the job and the file name.

## An operation that succeeded but missed some locations

An estimate or report can end with status `succeeded` and still have
failed to search some mailboxes (Observed). The operation's status alone does
not show this; the evidence is in the report files. `purview operation get
<case> <op> --check` downloads them and reports `collection`; to check by
hand, download the files with `purview download <case> <op>` and look,
inside the zip, at:

- for an estimate: `Locations-*.csv` rows with `Status=Failed`, and
  `Statistics-*.csv` rows with `StatType=Error`;
- for an item report: `Locations-*.csv` rows with `Status=Failed` (an item
  report has no `Statistics-*.csv`).

`purview parse failures <zip>` lists both, `purview parse coverage <zip>
--also <zip>` compares the failures of several estimates of one query, and `estimate`, `report` and
`export create` take `--strict`, which exits 4 when a run has failed
locations or its evidence cannot be read.

`purview operation get` exits 4 when the operation itself did not succeed
(`partiallySucceeded`, `failed` or `submissionFailed`), with the reasons.

## A case in `closing` status

`purview case list --status closing` shows cases in `closing` status. Some
cases were seen in that status in one snapshot; how long they stayed there
is not known (Observed). One observed close went from `active` to `closed`
within seconds without showing `closing` (Observed). `purview case close
<case> --wait` waits until a case it closes is `closed`; for a case already in
`closing`, check it with `purview case get <case>`.

## Write commands

These errors come from the write commands:

- **`ScopeUnverified`**: an action on an existing search was refused because
  the search's read did not show that it covers every tenant mailbox.
- **`SourcesUnverified`**: an action, or `search source add`, was refused
  because a search's additional sources do not equal the intended list in its
  description: a source is missing or extra, a mailbox source includes more
  than the mailbox, a source is on hold, or the list is missing or not of the
  tool's form. `purview search get <case> <search>` shows the sources; add a
  missing one with `purview search source add`, or create a new search.
- **`SourceRefused`**: a `--person`, `--team` or `--site` was refused before
  anything was sent. The message names the flag and its position
  (`--person #2`), not the value. A message naming `User.Read.All` (for a
  person) or `GroupMember.Read.All` (for a team) means the app registration
  lacks the directory permission: run `contrib/create-purview-app.sh` again
  with the registration's `CLIENT_ID`, then `purview auth login`.
- **`WriteOutcomeUnknown`**: a write was sent but its outcome is not known,
  for example because the connection dropped; the command lists what to
  check before trying again, because writes are never retried
  automatically.
