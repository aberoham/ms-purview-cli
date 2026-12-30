# purview

**Drive Microsoft Purview eDiscovery (Premium) through Microsoft Graph v1.0 from a terminal. It creates and closes cases, creates tenant-wide searches (behind a guard against generic queries) and searches over named people, teams, OneDrives and SharePoint sites, runs estimates, item reports and exports, places and releases holds on named sources, and creates, fills and exports review sets, each write sent only after a plan you approve. It downloads the resulting files and reads the zips on your computer: hit counts, failed locations, unique items and message bodies.**

[![Latest release](https://img.shields.io/github/v/release/aberoham/ms-purview-cli)](https://github.com/aberoham/ms-purview-cli/releases)
[![Continuous integration (CI)](https://img.shields.io/github/actions/workflow/status/aberoham/ms-purview-cli/ci.yml?branch=main&label=CI)](https://github.com/aberoham/ms-purview-cli/actions/workflows/ci.yml)
[![Licence](https://img.shields.io/github/license/aberoham/ms-purview-cli)](LICENSE)

Sibling project of [ms-entra-cli](https://github.com/aberoham/ms-entra-cli), sharing output, configuration and credential-storage conventions.

## What it does

`purview` is a command-line interface (CLI) for security, compliance and records staff holding the Purview eDiscovery Manager or eDiscovery Administrator role, and for artificial intelligence (AI) coding agents running under a skill file. Rules that an agent skill would otherwise state in prose are enforced in code by the write commands; [SKILL.md](SKILL.md) is the guidance for an agent.

Scope from [docs/SPEC.md](docs/SPEC.md), all built (holds on sites, OneDrives and teams are built ahead of their live checks; a Personal Storage Table (PST) export with a further option, such as `--html-transcripts`, downloads its report part only):

- list, inspect, create and close eDiscovery cases;
- create searches over every mailbox in the tenant (covering email and Microsoft Teams one-to-one and group chats), or over named people's mailboxes (`--person`), their OneDrives (`--with-onedrive`), SharePoint sites (`--site`) and teams' group mailboxes (`--team`). In field checks, a tenant-wide search missed known standard-channel, shared-channel and new private-channel posts, and returned an older private-channel post only from some people's mailboxes, while `--team` of the team that hosts the channel found each (Observed, [docs/api-notes.md](docs/api-notes.md)); to search a team's channels, pass `--team` for the host team (Derived);
- run estimates, item reports and item exports, poll the resulting operations and download their files;
- turn report zip archives into summaries (hit counts per location, failed locations and a profile of unique items);
- join a `.msg` item export to its report and stream message headers and body text from the zip archive;
- list a case's hold policies and show one with its sources, its effective scope and whether the policy reports itself applied, read-only (`hold list`, `hold get`);
- place a hold on named people's mailboxes and OneDrives, teams' group mailboxes and sites, with or without a query, and add a missing source of its list (`hold create`, `hold source add`); sites, OneDrives and teams are built ahead of their live checks;
- release one hold policy after checking what it holds (`hold release`).
- list a case's review sets and show one with its saved queries, read-only (`review-set list`, `review-set get`);
- create an empty review set and copy a search's results into one (`review-set create`, `review-set add`);
- export a review set, downloading its report files only (`review-set export`).

The read commands:

```bash
purview case list --status active
purview search get "Records research - Orders review 2026-11" <search>
purview hold get <case> --hold-id <id>
purview review-set get <case> --review-set-id <id>
purview operation list <case> --resolve --action report
purview operation get <case> <op> --wait --wait-timeout 30m
```

`purview kql` builds a Keyword Query Language (KQL) query from the same flags that `search create` takes, or takes one with `--kql`, and shows whether the guard would allow it, with no sign-in:

```bash
purview kql --term orders-api --participant alex@contoso.example
```

The write commands show a plan and send it only when approved; `--dry-run` shows the plan and sends nothing:

```bash
purview case create --topic "Orders review" --dry-run
purview search create "Records research - Orders review 2026-11" \
  --name "orders-api-mail" --term orders-api --participant alex@contoso.example --dry-run
purview estimate <case> <search> --dry-run
```

The local `parse` commands read a downloaded zip, a folder of unzipped report files, or a downloaded operation named by its case and operation identifiers, with no sign-in:

```bash
purview parse failures <estimate-zip>
purview parse locations <case-id> <op-id> --top 10
```

## Why it exists

Existing tools leave gaps across the eDiscovery workflow (recorded in [docs/SPEC.md](docs/SPEC.md) and [docs/api-notes.md](docs/api-notes.md)):

- **Purview portal:** supports every operation, but only by hand; per-location hit counts and failure details are inside the report zip files it returns (Observed).
- **Security & Compliance PowerShell:** creates and runs searches, but cannot download exports (Docs).
- **Azure CLI:** in live observations against a tenant, requesting a token for the Purview eDiscovery download application programming interface (API) failed with `AADSTS65002`, because first-party applications require pre-authorisation by the API owner (Observed).
- **Microsoft Graph Command Line Tools:** in live observations, this client obtained a Microsoft Graph token after consent, but received `AADSTS65001` for the download API, so it could search without being able to download (Observed).
- **A tenant-owned public-client app registration:** with no client secret, one refresh token was observed to obtain both the Microsoft Graph token and the Purview download token; `purview` is built on this flow (Observed).

## Status and roadmap

**What `purview` does:**

- **Authentication (`auth`):** sign in with a device code or in the system browser (`--browser`, Proof Key for Code Exchange (PKCE) on a loopback redirect), refresh both the Microsoft Graph token and the Purview download token, check token expiry and the Purview role (`auth status`), list accounts and sign out. `--read-only` requests `eDiscovery.Read.All` and records a read-only session that refuses every write.
- **Read commands (`case`, `search`, `hold`, `review-set`, `operation`, `download`):** list and show cases, searches (with their source lists), hold policies (with their sources, effective scope and whether the policy reports itself applied), review sets (with their saved queries) and operations (`--resolve` reads each operation for its true action, keeping any that could not be read marked on exit 4); poll an operation with `--wait` and check its evidence file with `--check`; print a case's scope record with `case record` (each search's query and sources, the operations matched to it through downloaded reports, the hold lists, and what the record cannot show; `--markdown` for a document); download files into the user data directory with size, zip and SHA-256 checks recorded in `manifest.json`.
- **Write commands (`case create`, `case close`, `search create`, `search source add`, `hold create`, `hold source add`, `hold release`, `review-set create`, `review-set add`, `review-set export`, `estimate`, `report`, `export create`):** plan and approve every Purview write before sending, with `--dry-run`, `--yes`, `--no-write` and `--expect-digest`. `search create` supports tenant-wide mailbox searches and searches over named people (`--person`), their OneDrives (`--with-onedrive`), SharePoint sites (`--site`) and teams (`--team`), sending the create and each source add as one approved series; `search source add` adds a missing source from a search's intended list. `estimate`, `report` and `export create` check search scope, the query guard and concurrency (`--after-running` or `--allow-concurrent`); `estimate` warns on hit counts after it runs, and `report` and `export create` refuse when the latest estimate is too large or unusable; `report` and `export create` require `--teams-context` or `--no-teams-context`, and `export create` checks the export's item count before downloading items parts. `export create --format pst` asks for mail as `.pst` files; with one of the further options, `--html-transcripts` to `--split-by-location`, it downloads only the report part, exiting 4 with the `download` command for the rest; `--include-partially-indexed` adds the search's partially indexed items, with `--advanced-indexing` as an option. `hold create` places a hold policy on named people's mailboxes (`--person`), with or without `search create`'s query flags, and adds each mailbox under one approval; the case's display name is typed to approve at a terminal; a hold name that another case's hold has is refused (`HoldNameInUse`). `hold source add` adds a mailbox of a hold's intended list that is missing. `hold release` deletes one hold policy named by `--hold-id`, after reading its whole scope; its digest covers the hold as read, `--yes` approves it only with `--expect-digest`, and the hold's display name is typed to approve at a terminal.
- **Local query check (`kql`):** build and check a KQL query offline against the guard, with `--agreed-term` and `config.json` overrides.
- **Local report and export readers (`parse`, `export index`, `export read`, `export attachment`, `export document`):** read estimate and item report zips, unzipped report folders, or downloaded operations (`<case-id> <op-id>`) for locations, failures, cross-run failure coverage (`parse coverage`), summaries, deduplicated items (`parse items`) and profiles (`parse profile`), with `--also` to pool several item reports; join the items of `.msg` and `.pst` export parts to their report (`export index`), stream message headers and bodies, those of attached messages among them, as JavaScript Object Notation (JSON) Lines (`export read`, refusing terminal standard output), write one attachment of any kind out, marked as downloaded from the internet and with warnings for kinds that act when shown or opened (`export attachment`), list OneDrive and SharePoint documents by their report rows, and write one out (`export document`). Local item readers leave out Microsoft 365 Copilot conversations unless `--include-copilot` is given.
- **Output and safety options:** `--json`, `--results-only`, `--plain`, `--select`, `--no-input`, `--verbose`, `--timeout`, `--trace` and `--wrap-untrusted`.

See [CHANGELOG.md](CHANGELOG.md) for what changed in each release and what is unreleased. See `man purview` (`FILES` for `config.json` and the data directory, `EXIT STATUS` for exit codes and `DIAGNOSTICS` for error codes).

**Planned roadmap (not yet built, no dates):**

- **Holds:** the live checks of holds on sites, OneDrives and teams (PR 8.0b and 8.0c), and `date>=` and `date<=` in the query of a hold with a site or OneDrive, which stay refused until a comparison over known documents passes them (phase 8; placing, adding to and releasing holds are built).
- **Review sets:** saved queries and tags (designed, phase 10; create, add and export are built).
- **Review-set export content:** reading what a review set's export holds. `review-set export` downloads its report files only and reads none; `download` fetches the content parts (built).
- **PST exports with further options:** download every part of an export made with `--format pst` and one of `--html-transcripts` to `--split-by-location`, once a live check has shown its layout (phase 9; each is built without the other).

## Safety

Design rules enforced in code by the write commands:

- **Holds only on approval:** `purview` places a hold only through an approved `hold create` or `hold source add` plan, releases one only through an approved `hold release` plan whose digest covers the hold as read, and never changes a hold's query or description or removes a single source.
- **No destructive case changes:** `purview` never deletes or reopens a case.
- **Plan before every write:** a Purview write is sent only after its plan is approved (`--dry-run` previews without writing, `--no-write` refuses every write before sign-in, interactive runs show the plan and prompt for confirmation, and non-interactive runs require `--yes`, which approves without a prompt). On every write command, `--expect-digest` checks the plan's SHA-256 digest: a mismatch exits 3 (`DigestMismatch`) without sending, or, with `--dry-run`, prints a warning and exits 0.

Protections active today:

- **Graph origin and redirects:** Microsoft Graph requests, paging links included, go only to `https://graph.microsoft.com:443` below `/v1.0/`, with redirects disabled. A test fails the build if `PATCH` or `PUT` appears in the source, or if `DELETE` appears anywhere but the one route that releases a hold policy.
- **Query guard (`purview kql`):** a tenant-wide query must be narrowed in every branch by a specific term or a `participants:` restriction on a full address; syntax outside a small KQL subset is refused. `search create`, `estimate`, `report` and `export create` all run the guard; on a search over named sources, the generic-term rule does not apply. See [docs/safety.md](docs/safety.md).
- **Download origin:** the download token goes only to the one `https` Purview download host on port 443 that each file names, never with the Graph token; a redirect to any other origin is refused without contacting it.
- **Credential storage:** tokens persist only in the operating system's credential store (macOS Keychain, Windows Credential Manager or Linux kernel keyring). `config.json` and account files hold no secrets.
- **Redaction:** everything the tool prints passes through a redactor that removes tokens it has seen; JSON is redacted as a value before serialisation, and `config.json` refuses to save a value the redactor recognises.
- **No tenant data in the repository:** a public-data lint (`tests/fixture_lint.rs`) runs in CI on every pull request and every push to `main`. It refuses real-looking globally unique identifiers (GUIDs), email addresses outside `*.example`, unapproved URLs and home-directory paths across code, documentation and tests. Tests use synthetic `contoso.example` and `fabrikam.example` data only.

## Platforms

Release builds cover macOS (Apple silicon and Intel, Developer ID signed and notarised), Linux (x86-64 and Arm64, statically linked with musl) and Windows (x86-64). Every archive is smoke-tested before a release is published, the Intel macOS one through Rosetta on an Apple silicon Mac. When the macOS builds fall back to GitHub's Intel image, the release does not wait for the Apple silicon test. The Windows binary is not code-signed.

## Install

### macOS and Linux (Homebrew)

```bash
brew install aberoham/tap/purview
```

The macOS binaries are signed with a Developer ID (`TeamIdentifier=2VLHJGU477`, identifier `com.aberoham.purview`) and notarised by Apple. See [troubleshooting](docs/troubleshooting.md#check-the-macos-signature).

### Windows

1. Download `purview-v<version>-x86_64-pc-windows-msvc.zip` and `checksums-sha256.txt`
   from the [releases page](https://github.com/aberoham/ms-purview-cli/releases).
2. Check the download against the published checksum. In PowerShell:

   ```powershell
   (Get-FileHash .\purview-v<version>-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash.ToLower()
   Select-String x86_64-pc-windows-msvc .\checksums-sha256.txt
   ```

   The two hashes must be identical.
3. Extract the archive. It holds one folder, `purview-v<version>-x86_64-pc-windows-msvc`;
   copy `bin\purview.exe` from inside it to a folder on your `PATH`.
4. Run `purview --help`.

Microsoft Defender SmartScreen may warn on the first run. Select **More info**, then
**Run anyway**, once you have checked the hash.

### Release archives, or from source

Release archives for every platform listed above are on the [releases page](https://github.com/aberoham/ms-purview-cli/releases). Each archive contains `bin/purview` on macOS and Linux (or `bin\purview.exe` on Windows) and the documentation under `share/doc/purview/`. Gatekeeper accepts a browser-downloaded macOS copy after an online check the first time it runs. Check the archive against `checksums-sha256.txt`.

Every release archive also carries a build provenance attestation, which shows that this repository's release workflow built it from the tagged commit. With the GitHub CLI (for Unix archives; Windows archives end in `.zip`):

```bash
TAG="v<version>"   # replace <version> with the release you downloaded
gh attestation verify "purview-${TAG}-<target>.tar.gz" --repo aberoham/ms-purview-cli \
  --signer-workflow aberoham/ms-purview-cli/.github/workflows/release.yml \
  --source-ref "refs/tags/$TAG"
```

`--signer-workflow` requires the release workflow as the signer, and `--source-ref` requires the build to come from that tag.

To build from source you need Rust 1.100 or later. Under rustup, `rust-toolchain.toml` selects the release CI uses:

```bash
cargo build --release --locked
./target/release/purview --help
```

On macOS, `cargo build` produces an ad-hoc-signed binary, whose identity changes with every build. `./contrib/install.sh` runs the tests, builds, signs the binary with your own stable local certificate, and installs it as `~/.local/bin/purview`. See [troubleshooting](docs/troubleshooting.md#a-source-build-on-macos).

## Set up

`purview` has no app registration of its own. Create a single-tenant public-client registration in your Microsoft Entra ID tenant before signing in.

1. **Create or update the app registration.** With the Azure CLI (signed in as a Cloud Application Administrator, Application Administrator or higher), run `contrib/create-purview-app.sh`. Run the commands below from the root of a source checkout, or from `share/doc/purview` in an unpacked release archive (`cd share/doc/purview` first), where the script is `contrib/create-purview-app.sh` too. It performs a dry run by default and changes nothing until you pass `--apply`.

   ```bash
   az login --tenant <tenant-id>
   TENANT_ID=<tenant-id> ASSIGN_USERS="alex@contoso.example" ./contrib/create-purview-app.sh
   ```

   Review the printed plan, then run the same command with `--apply`. By default, the script grants `eDiscovery.ReadWrite.All`, `eDiscovery.Read.All`, `User.Read.All` (directory user lookup for `--person`) and `GroupMember.Read.All` (team lookup for `--team`). To update an existing read/write registration created before `v0.6.0` for named sources, rerun the script with its `CLIENT_ID`, `TENANT_ID` and assignment set, then pass `--apply`; each user whose grant changed signs in again.

   `auth login --read-only` alone does not narrow the registration's grant. For a read-only setup, add `READ_ONLY=1` to both the dry run and the `--apply` run (for example `READ_ONLY=1 TENANT_ID=<tenant-id> ASSIGN_USERS="alex@contoso.example" ./contrib/create-purview-app.sh`), which grants `eDiscovery.Read.All` without `User.Read.All` or `GroupMember.Read.All`, and then sign in with the command the script prints at the end, which includes both identifiers and `--read-only`. Manual setup steps, consent options and script variables are in [docs/auth.md](docs/auth.md).

2. **Assign the Purview role.** In the Microsoft Purview portal, add the account that will sign in to the **eDiscovery Manager** or **eDiscovery Administrator** subgroup of the eDiscovery Manager role group.

3. **Sign in:**

   ```bash
   purview auth login --client-id <application-client-id> --tenant-id <tenant-id>
   purview auth status   # checks the token and the Purview role
   ```

   Add `--browser` to sign in in the system browser on the same computer instead of with a device code, or `--read-only` to request `eDiscovery.Read.All`. Both identifiers are saved with the account for later sign-ins. Tokens are stored only in the operating system's credential store; `config.json` and account files contain no secrets.

## Documentation

- [docs/purview.1](docs/purview.1): the manual page, every command, flag, configuration path (`FILES`), exit code (`EXIT STATUS`) and error code (`DIAGNOSTICS`); `man ./docs/purview.1` in a checkout; the Unix release archives carry it as `share/man/man1/purview.1`
- [docs/auth.md](docs/auth.md): permissions, the app registration (setup script and manual steps), consent choices and sign-in
- [docs/safety.md](docs/safety.md): write planning, approval, preflight checks, volume limits, unclear outcomes and the guard against generic tenant-wide searches
- [docs/troubleshooting.md](docs/troubleshooting.md): installing, verifying checksums and checking binary signatures; keychain prompts, sign-in, role and download errors
- [docs/macos-signing.md](docs/macos-signing.md): how macOS releases are signed and notarised
- [docs/api-notes.md](docs/api-notes.md): observed Microsoft Graph and Purview service behaviour
- [docs/SPEC.md](docs/SPEC.md): design, safety model and phased implementation plan
- [AGENTS.md](https://github.com/aberoham/ms-purview-cli/blob/main/AGENTS.md): repository rules, contracts and verification steps for contributors and AI agents
- [CHANGELOG.md](CHANGELOG.md): release history and unreleased changes

## Contributing

See [CONTRIBUTING.md](https://github.com/aberoham/ms-purview-cli/blob/main/CONTRIBUTING.md) for pull request scope, public-data rules and verification commands.

## Security

Report vulnerabilities privately; see [SECURITY.md](https://github.com/aberoham/ms-purview-cli/blob/main/SECURITY.md).

## Licence

MIT. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
