# Troubleshooting

This page covers installing and checking the `purview` binary, signing in,
reading cases and operations, downloading and parsing files, and errors from
write commands. It covers the error codes people meet in normal use; for the
complete list of error codes, see `man purview` (`DIAGNOSTICS`).

## Which binary is running

```bash
command -v purview
purview version
```

`purview version` prints the version, the commit and the build target, for
example `purview <version> <commit> aarch64-apple-darwin`. A release build reports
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
GitHub command-line interface (CLI) (for Unix archives; Windows archives end
in `.zip`):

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
`com.aberoham.purview` and notarised by Apple:

```bash
b="$(realpath "$(command -v purview)")"
codesign --verify --strict --verbose=2 "$b"
codesign -dv "$b" 2>&1 | grep -E '^(Identifier|TeamIdentifier)='
codesign --verify --strict --check-notarization "$b"
```

A release shows `Identifier=com.aberoham.purview` and
`TeamIdentifier=2VLHJGU477`. The notarisation check needs network access.

A copy downloaded with a browser carries the quarantine flag. Gatekeeper
then checks Apple's notarisation ticket online the first time it runs,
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
program. On Linux, the kernel keyring is held in memory, so a reboot clears
it and Linux users sign in again with `purview auth login` after each reboot.
If a stored credential cannot be read at all on any platform, sign in again
with `purview auth login`.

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

## Sign-in and credential errors

- **Open Authorization (OAuth) errors such as `invalid_grant`**: Microsoft
  Entra ID refused the sign-in or token refresh, for example because the
  refresh token expired or was revoked, the password changed, or a
  Conditional Access policy blocked it. Sign in again with `purview auth
  login` (add `--browser` if Conditional Access blocks the device code, or
  `--read-only` to keep a read-only session).
- **`AADSTS50105`** (in the OAuth error description): the account is not
  assigned to the app registration (Observed). With `auth login --browser`,
  the default browser profile may be signed in to another account; open the
  printed sign-in address in the right profile, or ask an administrator to
  assign the account to the enterprise application.
- **Refresh refused because the permission set changed** (JavaScript Object
  Notation (JSON) code `CommandFailed`): the app registration's permissions
  or consent changed since sign-in, and `purview` refuses to widen or narrow
  a stored session during refresh. Run `purview auth login` (or `purview auth
  login --read-only` for a read-only session, as the error prints).
- **`NoAccountClaim`**: the identity token returned by sign-in was missing or
  could not be read, or its `preferred_username`, `upn` and `email` claims
  were all absent or blank, so `purview` cannot name the account. Check the account and the app registration's token configuration
  in Microsoft Entra ID, then sign in again.
- **`CredentialLockBusy`**: another `purview` process held the per-account
  credential lock (or `credentials.lock` on Windows) for over 10 seconds.
  Wait for that process to finish and run the command again.
- **`CredentialLockFailed`**: `purview` could not create the lock folder,
  open or lock the credential lock file, for example because of permissions
  or a lock folder that is a link. Check permissions on the local data
  directory (see `man purview`, `FILES`), ensure the lock folder is a real
  directory, and try again.
- **`WriteRefused`**: `--no-write` or `PURVIEW_NO_WRITE` is set, which
  refuses every write command before sign-in; nothing was sent. Omit
  `--no-write` and unset `PURVIEW_NO_WRITE` when you intend to run a write.
- **`ReadOnlySession`**: the stored session cannot write for one of three
  reasons: the account signed in with `--read-only`; the stored credential
  predates the access record (made by an earlier release); or it is a
  read-write sign-in whose stored Graph token lacks
  `eDiscovery.ReadWrite.All`. Nothing was sent. Run `purview auth login`
  without `--read-only` (granting `eDiscovery.ReadWrite.All` to the app
  registration first if the token lacked it).

## 403 without the Purview role

`purview auth status` prints `Purview role: denied` (`purviewRole: "denied"`
under `--json`) when Graph answers its case read with HTTP 403. The likely
cause is that the account holds no eDiscovery role: it needs the eDiscovery
Manager or eDiscovery Administrator subgroup of the eDiscovery Manager role
group, assigned in the Microsoft Purview portal (Docs). That a missing role
gives 403 has not been observed yet (Assumption).

`Purview role: unknown` (`purviewRole: "unknown"` under `--json`) means the
read failed another way, such as a network error or a Graph outage; `purview
auth status --verbose` logs the request on standard error.

## Reads and operations

- **`AmbiguousCase` and `AmbiguousSearch`**: more than one case, or more than
  one search in the case, has that exact display name; the message lists each
  match's id, status (for cases) and creation date. Pass the id instead of
  the display name.
- **`CaseNotFound` and `SearchNotFound`**: no case, or no search in the case,
  has that exact display name. Check the spelling or find the id with
  `purview case list --name <text>` or `purview search list <case>`.
- **`AmbiguousHold`, `HoldNotFound` and `HoldPrecheckFailed`** (`hold get`):
  a `<hold>` matched several hold policies, by name or by one policy's id and
  another's name, or none; `--hold-id` matches ids only, never a name. The
  message lists ids and creation dates. Pass one id with
  `--hold-id`; `purview hold list <case>` lists them. `HoldPrecheckFailed`,
  which `hold create` and `hold source add` also give, means a later page of the case's hold list failed, the list stopped
  early, or it holds an entry with no usable id (or, for `<hold>` and for
  `hold create`'s name check, no readable name); retry once reads succeed. A first page that fails gives
  Graph's own error code instead.
- **`AmbiguousReviewSet`, `ReviewSetNotFound` and `ReviewSetPrecheckFailed`**
  (`review-set get`): a `<review-set>` matched several review sets, by name or
  by one set's id and another's name, or none; `--review-set-id` matches ids
  only, never a name. The message lists ids and creation dates. Pass one id
  with `--review-set-id`; `purview review-set list <case>` lists them.
  `ReviewSetPrecheckFailed` means a later page of the case's review-set list
  failed, the list stopped early, or it holds an entry with no usable id (or,
  for `<review-set>`, no readable name); retry once reads succeed. A first
  page that fails gives Graph's own error code instead.
- **`HoldNameInUse`** (`hold create`): a hold in the case has the name, or
  Graph refused it with HTTP 409 because a hold in another case has it. Hold
  names are unique across the tenant, and the plan can check only the case's
  own holds. Nothing was created and no source was sent; pass another
  `--name`, or keep the default name, which holds the case and the time.
- **`HoldQueryRefused`**: on `hold create`, the query holds `itemclass:` or
  `NEAR(n=N)`, which a hold's query may not hold; remove it, or place the
  hold without a query. On `hold source add`, the existing hold's query
  holds `itemclass:` or `NEAR(n=N)`, or cannot be parsed, so no source is
  added under it. Nothing was sent.
- **`HoldChanged`** (`hold create`): after approval the case was no longer
  active, its hold list could not be read in full, or the directory no longer
  gave a `--person` as planned. Nothing was sent; run the command again.
- **`HoldNotAddable`, `HoldChanged` and `HoldScopeUnverified`** (`hold source
  add`): the hold reads disabled (or its `isEnabled` cannot be read), which
  does not show that it no longer preserves content, or its query is not the
  one its hold list records; the case is no longer active, or the hold, its sources or the person's directory record changed
  between the plan and approval (run the command again); or a source of the
  hold has a shape the tool cannot read. Nothing was sent.
- **Exit 4 from `hold create` with no source sent, and no `resume`**:
  Graph's answer to the create gave no usable hold id, or an id that is not
  a hyphenated GUID. No source request was sent and the hold was not read
  back, so whether a hold was created, and what it holds, is not known.
  `purview --account=<you> hold list <case>` lists the case's holds; check
  any with the planned name with `purview hold get <case> --hold-id=<id>`,
  and follow the release rule below.
- **`QueryChanged` from `hold create` with no source sent**: Graph's answer
  to the create gave its hold id but a query other than the one sent. No
  source request was sent. The hold was read back by that id, and the
  result's `resume` gives the `purview hold get` command that reads it
  again. Follow the release rule below.
- **The release rule** for every hold the tool reports on: never release or
  remove a hold before a replacement is verified. The replacement is made with
  `purview hold create`, so that its hold list can be checked; one made any
  other way cannot be verified by this tool, and releasing the old hold then
  is the case owner's decision on their own checks. The replacement must read
  `effective: true` in `purview hold get` (`Success`, enabled, no errors,
  every source applied), with a `sourceCheck` that is not null, shows every
  listed source present and no source its list does not hold, and whose
  `query` reads `matches` (`null` only for a hold with no query; `changed` or
  `unreadable` fail); its sources must cover every location the old hold
  should keep, and its query must keep at least what the old one kept, which
  you compare yourself. A create that stopped part way does not qualify. Only
  a hold that `purview hold get` shows holding no source may be removed in the
  Purview portal without a replacement.
- **`hold release` exits 3 with `ConfirmationRequired` under `--yes`**:
  `--yes`, or `PURVIEW_YES=true`, approves a release only together with
  `--expect-digest` and the digest of the plan, at a terminal or not. Run
  the command with `--dry-run`, check the plan, and pass its `digest`. A
  `DigestMismatch` means the hold or its sources changed since that plan:
  read the new plan before approving it.
- **`HoldChanged` from `hold release`**: the case is no longer active, or the
  hold, its sources or its query check changed after the plan was shown.
  Nothing was sent; run the dry run again.
- **`WriteOutcomeUnknown` from `hold release`**: Graph gave no clear answer
  to the request, which is never sent again. The error says whether one read
  afterwards found the hold still present, no longer read, or unknown. Read
  it with `purview hold get <case> --hold-id=<id>` before anything else.
- **Exit 1 during `hold release --wait`**: the release was accepted, but a
  read of the policy failed with something other than no answer, 429 or a
  5xx, so whether it is gone is unknown. Read it with the `hold get` command
  the error names.
- **Exit 4 from `hold create` or `hold source add`**: the requests were sent,
  and the read after them gives reasons: `SourcesIncomplete` (a mailbox is
  missing; the result advises `purview hold source add` only when a complete
  read shows a listed mailbox absent from an enabled hold that still holds its
  list and query, and when the hold could not be read in full it gives the
  `hold get` command to check first),
  `QueryChanged`, `HoldNotRead`, `HoldScopeUnverified` or `HoldNotApplied`.
  From `hold create`, or from `hold source add` after its POST,
  `SourcesUnverified` means the description read back does not hold the hold
  list written or planned against, so `hold source add` cannot add to the
  hold. When the hold read back has `isEnabled` true and the result gives no
  `QueryChanged`, the result advises adding any missing mailbox in the
  Purview portal; it gives no such advice for a hold that reads disabled or
  whose `isEnabled` cannot be read. With `QueryChanged`, follow the release
  rule above.
  A source reads `notApplied` while the hold is pending, which is not a
  reason; a hold may take up to 24 hours to apply. Read it again later with
  the result's `resume` command.
- **`ResolveRequired`**: `purview operation list` was given `--action report`
  or `--action export` without `--resolve`. The operation list shows both
  item reports and exports as `exportResult` (Observed), so `purview` needs
  `--resolve` to read each operation individually and tell them apart.
- **`OperationNotRead`** (exit 4, `Incomplete`): `purview operation list
  --resolve` could not read one or more operations (or an entry had no valid
  id or returned another id). The remaining operations are still listed,
  unreadable rows keep their list `ACTION` marked ` (not read)`, and under
  `--json` each carries `resolveError`. Retry, or inspect an affected
  operation with `purview operation get <case> <op>`.
- **`ForeignOrigin`**: Microsoft Graph returned a paging link outside
  `https://graph.microsoft.com:443/v1.0/`, which `purview` refuses to follow
  so the Graph token never leaves that origin. Retry the command; if it
  persists, check for a proxy rewriting responses.
- **`CommandFailed`**: catch-all JSON error code (`status: 0`) for failures
  without a dedicated code, including bad arguments or configuration values,
  input/output errors, unreachable endpoints, credential-store failures and a
  refresh whose permission set changed. Read the `message`, and re-run with
  `--verbose` for network or Graph calls.

## 401 or 403 on a download

`purview download` sends the download token, not the Graph token, to the
Purview download host. Two errors mean the token is missing or refused:

- **`DownloadNotConsented`**: the account has no download token, because the
  app has no consent for `eDiscovery.Download.Read` on the Purview eDiscovery
  app. Grant the consent (see `docs/auth.md`, "`AADSTS65001` and
  `AADSTS65002`"), then run `purview auth refresh`.
- **`DownloadRefused`** with status 401 or 403: the download service refused
  the token. Run `purview auth refresh` and run the download again. If it is
  refused again, check that the consent above exists and that the account
  holds an eDiscovery role. A Graph token sent to the download host is
  answered with 401 (Observed), so a tool or script that uses a Graph token
  there fails the same way.

A file whose details make it impossible to download (no name, no download
address, or a host the tool does not accept) is found before any file is
fetched. The command writes the other files, then exits 4 with
`FileNotDownloadable` for that one.

Either error, `DownloadNotConsented` or `DownloadRefused`, stops the
download with exit 1; files after the refused one are not tried. Files
already written stay recorded in `manifest.json` in the output directory,
and running the same command again fetches only what is still missing. With
`--overwrite` it fetches every file again.

## 400 on a download: `DownloadLinkExpired`

The download service answered a file of an item report or an export,
created at least two weeks before or at a time Graph did not give, with
HTTP 400. In field use, such files were refused this way two to three
weeks after the operation, while newer ones downloaded (Observed; the
two-week cut-off is Derived and not documented). The link has probably
expired, though a 400 can have other causes.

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

## Other download errors

- **`FileNotDownloadable`** with exit 1: the operation's `action` and its
  `@odata.type` disagree about whether it is an add to a review set, or an
  add's type is missing or not one `purview` knows, so the
  tool cannot tell whether Graph's `size` is each file's length. Nothing is
  downloaded. Inspect it with `purview operation get --json`.

- **`TargetExists`**: the output path already holds a file that is not a
  verified download of this file. The message names the file by its position
  among the files this command downloads (`file 2 of the 3`): the operation's
  files in the order `purview operation get` lists them, without those left
  out by `--file`, by the command's own choice of files, or as not
  downloadable. A file with no manifest entry that could be the
  server's file is downloaded again and compared first; the error then means
  the two differ. Pass `--overwrite` to replace it with the server's file,
  move the file aside, or pick another `--out` directory.
- **A file kept but not checked** (exit 4, a reason such as
  `DownloadLinkExpired` naming `file 1 of 2`): a file already on disk had no
  manifest entry that could be trusted, often one an earlier release recorded
  as recovered without a check, and the download service refused the new
  download needed to compare it, usually because the operation's links have
  expired. The file is kept with no manifest entry, and the other files were
  handled. To check it, run the action again (`purview report` or `purview
  export create`) and download the new operation's files; or read the zip by
  giving its path to `parse` or `export`, which read it as given.
- **`TargetAppeared`**: another writer created the target file while the
  download ran; `purview` keeps that file and discards its temporary file.
  Inspect the file there, or re-run with `--overwrite` to replace it.
- **`PublishUnsupported`**: the file system does not support hard links,
  which publishing without `--overwrite` uses to avoid replacing a file
  created concurrently. Pass `--overwrite` (which publishes by renaming) or
  download to a file system that supports hard links.
- **`ManifestWriteFailed`**: the file was downloaded, verified and published,
  but `manifest.json` could not be updated. Fix the file-system or permission
  problem in the output directory and run the download again; the next run
  downloads the file again, compares it with the one on disk, and records the
  one on disk in `manifest.json` when they match. If they differ, that run
  refuses with `TargetExists`; pass `--overwrite` to replace the file with the
  new download.

## An operation that succeeded but missed some locations

An estimate can end with status `succeeded` and still have failed to search
some mailboxes (Observed), and a report is taken to do the same (Assumption).
The operation's status alone does not show this; the evidence is in the
report files. `purview operation get <case> <op> --check` downloads them and
reports `collection`; to check by hand, download the files with `purview
download <case> <op>` and look, inside the zip, at:

- for an estimate: `Locations-*.csv` rows with `Status=Failed`, and
  `Statistics-*.csv` rows with `StatType=Error`;
- for an item report: `Locations-*.csv` rows with `Status=Failed` (an item
  report has no `Statistics-*.csv`).

`purview parse failures <zip>` lists both, `purview parse coverage <zip>
--also <zip>` compares the failures of several estimates of one query, and
`estimate`, `report` and `export create` take `--strict`, which exits 4 when
a run has failed locations or its evidence cannot be read. Every `parse`
subcommand also accepts `<case-id> <op-id>` (reading the operation's
downloaded report from the data directory) or an unzipped report folder in
place of `<zip>`, and `parse items` and `parse profile` take `--also` to
de-duplicate across several item reports together.

`purview operation get` exits 4 when the operation itself did not succeed
(`partiallySucceeded`, `failed` or `submissionFailed`), with the reasons.

## Parsing and export errors

- **`ReportNotDownloaded`**: `purview parse <subcommand> <case-id> <op-id>`
  found no report of that operation in the data directory that the manifest
  records as evidence (or the directory or `manifest.json` is a link, or the
  file size no longer matches `manifest.json`; a file system error such as a
  refused permission is `CommandFailed` instead). Download it with `purview operation get
  <case-id> <op-id> --check` (moving any altered file aside first), or pass
  the path of the zip or folder directly.
- **`ReportFolderRefused`**: a folder passed to `purview parse` exceeded
  `limits.report_zip_entries` or the byte limits, is a link to a folder, or
  contains a report file that is a link or not a regular file. Pass the real
  folder path holding only the unzipped report's regular files, read the
  original `.zip`, or raise `limits.report_zip_entries` in `config.json`.
- **`HostileZip`**: a zip failed safety checks before or during reading: it
  is not a valid zip, has more entries than `limits.report_zip_entries`
  (default 1,000) or `limits.export_zip_entries` (default 1,000,000), holds
  an unsafe entry path, or exceeds the decompressed byte limits (4 GiB per
  entry or 64 GiB total for a report zip) or the 1,000:1 compression ratio
  past 1 MiB. Confirm the archive is an unmodified Purview download; for a
  legitimate archive above the entry cap, raise `limits.report_zip_entries`
  (the `parse` commands) or `limits.export_zip_entries` (`export index`) in
  `config.json`. `export read`, `export attachment` and `export document` read
  no configuration file, so their built-in limits cannot be raised.
- **`NotAReportZip`**: the zip or folder does not hold the report files the
  command needs (for example `Locations-*.csv` for `parse locations`,
  `Statistics-*.csv` for `parse coverage`, or `Items_N_*.csv` for `parse
  items` and `parse profile`). Pass an estimate zip for `parse coverage`, or
  an item report zip (or an export's `Reports-*.zip` part) for `parse items`
  and `parse profile`.
- **`RecordTooLarge`**: a comma-separated values (CSV) record exceeded
  `limits.csv_max_record_bytes` in `config.json` (default 64 MiB). Raise
  `limits.csv_max_record_bytes` in `config.json` if the record is genuinely
  that large, or check the file for an unclosed quote.
- **`TooManyUnique`**: `parse items` or `parse profile` found more unique
  items than `--max-unique` allows (default 2,000,000). Raise `--max-unique`,
  narrow the filters, or use `parse items --all-rows` to stream without
  de-duplicating.
- **`PstPart`**: the zip given to `export document` belongs to a Personal
  Storage Table (PST) export and holds no document of the name given to
  `--entry`. A PST export keeps its documents in an `Items.*.zip` part, so
  give that part. For the mail in the `.pst` files, use `purview export
  index`, `export read` and `export attachment`.

## A case in `closing` status

`purview case list --status closing` shows cases in `closing` status. Some
cases were seen in that status in one snapshot; how long they stayed there
is not known (Observed). One observed close went from `active` to `closed`
within seconds without showing `closing` (Observed). `purview case close
<case> --wait` waits until a case it closes is `closed`; for a case already in
`closing`, check it with `purview case get <case>`.

## Write commands

These errors come from the write commands (`case create`, `case close`,
`search create`, `search source add`, `estimate`, `report` and `export
create`):

- **`ConfirmationRequired`, `Declined` and `DigestMismatch`** (exit 3;
  nothing was sent):
  - `ConfirmationRequired`: `--yes` was not passed and the command could not
    prompt (standard input or standard error is not a terminal, or
    `--no-input` is set). Review a `--dry-run` plan and pass `--yes`, or run
    at a terminal without `--no-input`.
  - `Declined`: the interactive prompt (`Apply? [y/N]`, or the typed case
    name for `case close`, `hold create` and `hold source add`) was
    declined. Re-run and confirm when ready.
  - `DigestMismatch`: with `--expect-digest` on any write command, the
    plan's digest differed from the approved one. Compare the two plans. On
    `report` and `export create` the default name (`naming.export_name`),
    and on `hold create` the default hold name (`naming.hold_name`),
    includes the time, so running again a minute after a dry run produces
    another request; pass the exact `--name` and `--expect-digest` printed on
    the dry run's plan. A `case create` default name holds the month, and any
    `naming` template with a date or time variable changes the same way: pass
    the value explicitly, or approve the new plan.
- **`GenericQuery` and `KqlNotUnderstood`**:
  - `GenericQuery`: the query guard found a branch of the Keyword Query
    Language (KQL) query that can match messages without a specific term or a
    full-address `participants:` restriction. Run `purview kql` to see how
    each term is classified, then add a specific term, pass `--agreed-term`,
    add a `participants:` address, narrow to named sources (`--person` or
    `--team`), or override with `--allow-generic --reason`.
  - `KqlNotUnderstood`: the query uses a construct the guard's parser does
    not accept, or contains a URL; up to 10 problems are numbered with column
    positions. Rewrite the query using supported KQL (see `docs/safety.md`);
    no override bypasses this error. `NEAR` is read only as `NEAR(n=N)` in
    upper case, `N` from 1 to 50 with no spaces, between two words or
    phrases, alone or in parentheses of its own; `ONEAR` is refused.
- **`NearNeedsNamedSources`**: the query holds `NEAR(n=N)` and the search
  covers every mailbox. `NEAR` is accepted only on a search with named
  sources: create the search with `--person` or `--team`. `--allow-generic`
  does not override this. Nothing was sent.
- **`CaseNameInUse` and `SearchNameInUse`**: a case (in any status) or a
  search in the case already has the planned display name; the message lists
  each matching id. Choose another `--topic` or `--name`, or pass
  `--reuse-existing` to `case create` to reuse a single active case with that
  name.
- **`CaseNotActive`**: `search create` or `search source add` found the case
  in a status other than `active`. Choose an active case or create a new one with `purview case
  create`.
- **`CaseHasHolds` and `ClosePrecheckFailed`**:
  - `CaseHasHolds`: `case close` found custodians, non-custodial data sources
    or legal holds on the case, and closes only a case with none of them.
    `purview` never removes a custodian or data source, and releases a hold
    only through `purview hold release`, which the message names for each
    hold. Whether to release a hold, or to remove a custodian or data source
    and so its hold, is the case owner's decision, and a hold is released only
    under the release rule above (a verified replacement, or a hold that
    `purview hold get` shows holding no source).
  - `ClosePrecheckFailed`: `case close` could not confirm that the case may
    be closed: it is not `active`, it lacks `naming.marker` and was not
    created by the signed-in account (pass `--any-case` to close a case made
    another way), or reading the case or its hold lists failed or stopped
    before the last page (retry or check with `purview case get <case>`).
- **`ScopeUnverified`, `ScopeNotAllowed` and `SearchHasSources`**:
  - `ScopeUnverified`: an action on an existing search was refused because
    the search had no `dataSourceScopes`, or one of its source lists could
    not be read to its last page. Check the search with `purview search get
    <case> <search>`; retry if a read failed transiently, or create a new
    search with `purview search create`.
  - `ScopeNotAllowed`: the search's `dataSourceScopes` is not
    `allTenantMailboxes`. Actions run only on searches with that scope (over
    every tenant mailbox or a verified intended list of named sources);
    create a new search with `purview search create`.
  - `SearchHasSources`: the search has custodian or non-custodial data
    sources, or has additional sources with no intended list written in its
    description by `purview search create`. Inspect it with `purview search
    get <case> <search>` and create a new search with `purview search
    create`.
- **`SourcesUnverified`**: an action, or `search source add`, was refused
  because a search's additional sources do not equal the intended list in its
  description: a source is missing or extra, a mailbox source includes more
  than the mailbox, a source is on hold, or the list is missing or not of the
  tool's form. `purview search get <case> <search>` shows the sources; add a
  missing one with `purview search source add`, or create a new search.
- **`SourceRefused`**: a `--person`, `--team`, `--site`, `--with-onedrive`,
  or reserved marker in the description was refused before anything was sent.
  The message names the flag and its position (`--person #2`), not the value.
  A message naming `User.Read.All` (for a person) or `GroupMember.Read.All`
  (for a team) follows any HTTP 403 from the directory read, so first check
  in Microsoft Entra ID whether the app registration holds that permission.
  If it does not, run `contrib/create-purview-app.sh` again with `TENANT_ID`, the
  registration's `CLIENT_ID` and an assignment (`ASSIGN_USERS`,
  `GROUP_OBJECT_ID` with `CONSENT=tenant`, or `ALLOW_ALL_TENANT_USERS=1` with
  `CONSENT=tenant`), without `READ_ONLY=1`, review the dry-run plan, and run
  the same command with `--apply`; then run `purview auth login`.
- **`SourcesIncomplete`** (exit 4): on `search create`, the search was
  created, but one or more planned additional sources were refused, unclear,
  not sent, or absent when read back (listed in `sourceOutcomes`). Add any
  missing source with `purview search source add`, or create a new search if
  Graph returned no valid search id. On `search source add`, Graph accepted
  the source but the read-back (`result.readBack`) did not show it, or could
  not be read; run `purview search get` to check before adding it again. A
  refused or unclear `search source add` request fails like any other write.
- **`ConcurrentOperation`**: `estimate`, `report` or `export create` found an
  unfinished operation of its kind in the case that may be a duplicate
  (estimates for `estimate`; item reports or exports for `report` and `export
  create`). Wait for it with `purview operation get <case> <op> --wait`, pass
  `--after-running` to wait before planning (dry runs do not wait, and
  `--after-running` conflicts with `--no-wait`), or pass `--allow-concurrent`
  to start another. Graph's operation records do not say which search an
  operation runs (Observed), so the check covers the whole case: pass
  `--allow-concurrent` when you know every operation listed is another
  search's.
- **`TooLarge` and `VolumeUnchecked`**: run `purview estimate <case>
  <search>`, check `collection` and any volume warnings, then run `purview
  report` or `purview export create`.
  - `TooLarge`: the search's latest estimate exceeds `volume.max_export_size`
    in `config.json` (default 10 GiB). Narrow the query and estimate again,
    or override with `--allow-large --reason`.
  - `VolumeUnchecked`: `report` or `export create` found no current,
    succeeded estimate with an `indexedItemsSize` to compare against
    `volume.max_export_size` (for example no estimate yet, an unfinished or
    failed estimate, a `partiallySucceeded` estimate within the limit, or a
    search changed after its latest estimate). Run `purview estimate <case>
    <search>` first, or override with `--allow-large --reason`.
  - `export create` and `review-set add` with `--include-partially-indexed`:
    this tool's estimates do not count partially indexed items, so another
    estimate does not help. The command fails with `VolumeUnchecked`, or with
    `TooLarge` when the indexed items alone pass the limit. Leave out
    `--include-partially-indexed`, or pass `--allow-large --reason`.
- **`SearchChanged`**: the search (its query, the guard's verdict, its named
  sources, or its latest estimate for `report` or `export create`) changed
  between planning and the recheck after approval; nothing was sent. Run the
  command again to review a new plan.
- **`UnexpectedLocation`**: Graph answered an action request with a successful status
  other than 202, a `Location` header that did not name an operation of the
  case in a known form, or an operation whose action or detail did not match
  what was sent. The operation may still be running, and nothing was
  downloaded; run the `purview operation list` command printed in the error
  (with `--resolve` for reports or exports) before retrying.
- **`ItemsNotDownloaded`** (exit 4 on `export create`): the items parts were
  not downloaded, because the report part's item count exceeded `--max-items`
  (or `volume.export_items_per_estimated_item`, default 10 times the latest
  estimate), the items parts exceeded `--max-size`, no limit could be set,
  the report part was missing or could not be read (so nothing was counted),
  `--max-size` was given and Graph did not report a part's size, the export's
  `additionalOptions` could not be confirmed, or a `--format pst` export used
  one of the further options (`--html-transcripts` to `--split-by-location`).
  Read the
  message for which applies. Review what was counted with the requester, then run
  the `purview download` command printed in the message to fetch the items
  parts.
- **`WriteOutcomeUnknown`**: a write was sent but its outcome is not known,
  for example because the connection dropped or Graph answered 429 or 5xx;
  the command lists what to check before trying again, because writes are
  never retried automatically. Purview may not list a new operation at once,
  so run `purview operation list` again before sending another request.

For the complete list of error codes and exit-4 reason codes, see `man
purview` (`DIAGNOSTICS`).
