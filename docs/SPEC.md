# `ms-purview-cli` (`purview`): specification and implementation plan

Status: v3, 2026-11-26, for maintainer review. Revised after two review rounds. The review
history (reviews, dispositions and the frozen v1) is private working material. It lives
outside the published tree and must not ship in the public repository; the public-data lint
fails if a `docs/reviews/` directory is present (section 8.1).

Target repository: `github.com/aberoham/ms-purview-cli`, MIT licence. Binary: `purview`.
Sibling of `aberoham/ms-entra-cli` (`entra`).

**Evidence labels.** Every claim about the service carries one of these:

| Label | Meaning |
|---|---|
| **Observed** | Recorded in the maintainer's private API notes of 2026-11-25, from live calls against one tenant |
| **Observed (trace)** | Seen in the raw request and response recordings of the same day, not written into the notes. No design decision rests on one of these without an observation gate (section 12.1) |
| **Prototype** | What the maintainer's private Python prototype does in its source code; evidence of what was requested, not of what the service guarantees |
| **Docs** | Microsoft Learn only |
| **Derived** | Inferred from observations |
| **Assumption** | Not checked against the service |

Measurements come from one observed tenant. The spec gives ratios, timings and orders of
magnitude, not that tenant's counts. `docs/api-notes.md` (section 9) is the public version of
the notes and follows the same rule.

---

## 1. Purpose, non-goals, audience

### Purpose

`purview` drives Microsoft Purview eDiscovery (Premium) through Microsoft Graph v1.0
(`/security/cases/ediscoveryCases`) from a terminal. It:

- lists, inspects, creates and closes cases;
- creates searches over every mailbox in the tenant, which covers mail and Teams chats.
  Standard-channel posts are stored in the team's group mailbox (Docs), and a search over
  every mailbox missed known standard-channel posts (Observed), so such a search does not
  find them (Derived; `docs/api-notes.md`). In field checks, such a search missed a
  shared-channel post and a new private-channel post, and returned an older
  private-channel post only from some people's mailboxes, while a search of the group
  mailbox of the team that hosts the channel found each (Observed, #89). The
  plans of `search create`, `estimate`, `report` and `export create` say so when the query
  can match Teams items. Named-search plans identify the named teams whose group mailboxes
  are searched for channel posts and the named people whose mailboxes are searched for
  chats, and say that those mailboxes may hold copies of older private-channel posts
  (Derived, #89). The summaries
  of `parse profile` and `export read` describe tenant-wide coverage;
- runs estimates, item reports (`exportReport`) and item exports (`exportResult`), polls the
  resulting operations and downloads their files;
- turns report zips into summaries: hit counts per location, failed locations, and a profile
  of the unique items;
- joins an item export to its report and reads message headers and body text, streamed from
  the zip, so a records question can be answered from the terminal;
- lists cases and each case's hold policies with their sources, read-only (`case list`,
  `hold list`, `hold get`), so a clean-up of old cases can be planned;
- lists a case's review sets and shows one with its saved queries, read-only (`review-set
  list`, `review-set get`).

The tool places a hold only on named sources (people's mailboxes and OneDrives, teams'
group mailboxes and sites), through `hold create` and `hold source add` (PR 8.2), and
releases one hold policy per approved plan through `hold release` (PR 8.3). Phase 8 (section 11) designs
commands that place, extend and release holds. The design is in sections 3.5 (`hold`),
4.3, 5.5, 6.2, 6.10, 7.5, 11 and 12.5. The read-only `hold list` and `hold get` are built
(PR 8.1), and so are `hold create` and `hold source add`, with or without a query (PR
8.2), and `hold release` (PR 8.3). Their sites, OneDrives and teams are built ahead of the
live checks PR 8.0b and 8.0c, which run from that build; until those pass, what Graph does
with a hold's site source or a team's group mailbox is an Assumption.

### Non-goals

- **Placing or releasing holds.** There is no command that adds custodians, non-custodial
  data sources or legal holds, apart from the hold policies of `hold create` (PR 8.2, on
  named people's mailboxes). `case close` reads holds, read-only, from phase 2, and
  `hold list` and `hold get` read them from PR 8.1. Releasing holds is out of scope. Phase 8, built
  only in part, replaces this non-goal: once it ships, the tool places hold policies on
  named people, teams and sites, adds listed sources to them, and releases a whole hold
  policy in an active case (section 6.10). It still never adds custodians or non-custodial data
  sources, never changes a hold's query or description, and never removes one source from
  a hold.
- **Deleting cases.** Graph v1.0 documents no case delete. Delete cases in the portal.
- **Reopening cases.** `reopen` exists in the Graph documentation (Docs). The tool does not
  call it; reopening is a manual change made in the portal.
- **Analytics, and the tenant-wide SharePoint and OneDrive scope** (`allTenantSites`).
  Since phase 7 a search may name people (their mailboxes and OneDrives) and
  SharePoint sites as additional sources (section 3.5). `allTenantSites` stays out. Review
  sets and their tags were a non-goal until 14 December 2026; phase 10 adds them (section
  3.5, "Review-set commands"). PR 10.1 built `review-set list` and `review-set get`, which
  only read, PR 10.2 `review-set create` and `review-set add`, and PR 10.3 `review-set
  export`; the writes of PR 10.4 are designed, not built.
- **Purging data.** Graph's `purgeData` is `POST …/searches/{search}/purgeData`, to
  "Delete Exchange mailbox items or Microsoft Teams messages contained in an eDiscovery
  search", at most 100 items per location (Docs, "ediscoverySearch: purgeData";
  "caseOperation resource type" lists the action). The tool never sends it.
- **National clouds** (US Government Community Cloud High, Department of Defense, China).
- **Rendering attachments, or extracting them in bulk.** `export read` reports each
  attachment's name, size, `contentType` and whether it is embedded, and not its content,
  except that an attached message is read as the item is (section 4.13).
  `export attachment` writes one attachment of one item to disk, named by `--entry` (and
  `--index` when the item has more than one), whatever its kind.
- **Anything specific to one organisation.** No tenant id, client id, organisation name,
  domain, naming policy or policy text appears in code, docs, tests or fixtures. All of these
  come from config or flags.

### Audience

- Security, compliance and records staff who hold the Purview eDiscovery Manager or
  eDiscovery Administrator role.
- AI coding agents that run the tool under a `SKILL.md`. The tool enforces in code the rules
  a skill would otherwise state in prose.
- Rust engineers who implement it from this document.

---

## 2. Prior art and why not existing tools

- **Purview portal.** It does everything, but only by hand. Per-location hit counts and
  failure details are inside zips that the portal hands back one at a time.
- **Security & Compliance PowerShell** (`New-ComplianceSearch`, `New-ComplianceSearchAction
  -Export`). It creates and runs searches but cannot download exports; downloads need the
  portal's export tooling (Docs).
- **Azure command-line interface (CLI)** (client `04b07795-…`). A token for the Purview
  eDiscovery app (`b26e684c-5068-4120-a679-64a5d2c909d9`) fails with `AADSTS65002`: first-party
  apps need pre-authorisation by the API owner, which consent cannot provide (Observed).
- **Microsoft Graph Command Line Tools** (client `14d82eec-…`, used by Graph PowerShell and
  the Graph CLI). It obtains a Graph token with `eDiscovery.ReadWrite.All` after per-user
  consent, but gets `AADSTS65001` for the eDiscovery app (Observed). It can search but cannot
  download.
- **An app registration of one's own** (public client, no secret). One refresh token yields
  both the Graph token and the download token (Observed). `purview` is built on this.
- **The maintainer's Python prototype.** It proved the flow, including trace recording.
  `purview` replaces it with signed binaries, keychain storage, safety checks in code and
  report parsing.

---

## 3. Command reference

### 3.1 Global flags

| Flag | Env | Meaning |
|---|---|---|
| `--json` | `PURVIEW_JSON` | JSON output; shapes per exit code in section 3.3. A format flag on the command line wins over the other format's variable (`--plain` over `PURVIEW_JSON=true`, `--json` over `PURVIEW_PLAIN=true`); with both flags, or both variables and no flag, JSON wins |
| `--results-only` | `PURVIEW_RESULTS_ONLY` | With `--json` and exit 0, print `results` without the envelope |
| `--plain` | `PURVIEW_PLAIN` | Tab-separated values (TSV), no header. Refused by the commands that write JSON Lines (`parse items`, `export index`, `export read`) |
| `--select COLS` | `PURVIEW_SELECT` | Table or `--plain` columns by header name. An unknown name is an error, raised before sign-in in every output format; the error does not repeat the name. Each table's columns are listed under its command in `docs/purview.1` |
| `--account EMAIL` | `PURVIEW_ACCOUNT` | Stored identity to use. Matches the stored account key, or the `upn` claim recorded at sign-in, case-insensitively. No alias resolution (there is no `/me` read) and no fallback to another account |
| `-v, --verbose` | `PURVIEW_VERBOSE` | Requests and sign-in steps on stderr, through the redactor (section 6.8) |
| `--timeout SECS` | `PURVIEW_TIMEOUT` | Per-request Graph timeout. `0` means 60; at most 600. Downloads use their own timeouts (section 4.7) |
| `--no-input` | `PURVIEW_NO_INPUT` | Never prompt. A write without `--yes` stops with exit 3 |
| `--no-write` | `PURVIEW_NO_WRITE` | Refuse every write command before sign-in, with error code `WriteRefused` |
| `--yes` | `PURVIEW_YES` | Approve a write without the interactive prompt |
| `--dry-run` | none | Run the read-only preflight, print the plan, send no write, exit 0. Wins over `--yes` |
| `--trace DIR` | `PURVIEW_TRACE_DIR` | Record Graph and download exchanges as JSON (section 4.9) |
| `-V, --version` | none | Print what `purview version` prints, as plain text, after any command too; `purview --json version` gives JSON |
| `-h, --help` | none | Help for the command, on stdout, exit 0 |
| `--wrap-untrusted` | `PURVIEW_WRAP_UNTRUSTED` | In JSON, wrap free text that tenant users or outside senders control as `[UNTRUSTED:<id>]…[/UNTRUSTED:<id>]`, with one random id per document and an `untrustedNotice` in the envelope. It covers every non-empty string under a key in `output::UNTRUSTED_KEYS`, at any depth, in arrays and nested objects too (one exception: `case create`, and `search create` without sources, leave unwrapped the name, description and query they made from the operator's flags, the `naming` settings and the signed-in account's address, where the document repeats them unchanged, #53): names, descriptions, queries and file names, the guard's uncommon words, the location and message fields of report files, the subject, address, body, header, entry, status and match fields of `export read`, `export index`, `export attachment`, `export document`, `parse items` and `parse profile`, and a document's file name, extension, original path, link and authors. A JSON Lines run uses one id for the run and prints the notice on stderr; `--results-only` prints the wrapped results without the notice, except where a non-zero exit prints the whole document (exit 3, exit 4, and `download`'s exit 130) |

`PURVIEW_CONFIG_DIR` is an environment variable only; there is no flag. `--color` is not
offered: `entra` keeps it only for compatibility, and `purview` has none to keep.

### 3.2 Command classes

| Class | Network | Changes |
|---|---|---|
| **local** | none, no sign-in | nothing outside the local filesystem |
| **auth** | the Microsoft identity platform only: the device-code, authorization (browser, through the system browser and a loopback listener) and token endpoints | local credentials and account metadata |
| **read** | Graph `GET`, download `GET`, and token-endpoint refreshes | nothing in the tenant; downloads write local files |
| **write** | Graph `GET` for preflight, token-endpoint refreshes, then exactly one Graph `POST` after approval (a search with sources, and `hold create`, send an approved series, section 6.2) | Purview state: see section 6.1 |

Built in PR 8.3: `hold release` sends one Graph `DELETE` after approval in place of the
`POST`, the only `DELETE` the tool sends (sections 4.3 and 6.10). The
review-set writes of phase 10 are `POST`s.

`--no-write` blocks the write class. It does not block auth commands, which change only
local state, as in `entra`.

### 3.3 Exit codes and JSON outcomes

`cli::execute_with` returns `Outcome { exit_code, stdout_value }`. A fatal error is an
`Err(PurviewError)`, and the top-level printer turns it into exit 1. Exit codes 3, 4 and 5
are not errors at that level, so nothing is appended to output already written.

Document-producing commands write one JSON document on stdout under `--json`. JSON Lines
(JSONL) commands (`parse items`, `export index`, `export read`) write one record per line and
nothing else on stdout, whatever the exit code; their summary and any reasons go to stderr.

| Code | Meaning | `--json` stdout for document-producing commands |
|---|---|---|
| 0 | Success, including a write applied or a `--dry-run` | `{"results": …, "count": …}`. For a write, `results` is `{"applied": true|false, "plan": {…}, "result": {…}|null}` and `count` is 1. `--results-only` prints that inner object |
| 1 | Failure, including argument errors, guard refusals and `WriteRefused` | `{"error": {"code", "status", "message"}}` |
| 3 | Write not applied: no `--yes` in a non-interactive run, the user declined, or the plan's digest is not the one given with `--expect-digest` | `{"plan": {…}, "applied": false, "error": {"code": "ConfirmationRequired", "Declined" or "DigestMismatch", "status": 0, "message"}}` |
| 4 | Finished but incomplete: operation `partiallySucceeded`, `failed` or `submissionFailed`, an unknown terminal status, `--strict` with failed locations or missing evidence, items that failed to parse or join, an export's parts not downloaded (`ItemsNotDownloaded`: past the item or size limit, when the report part cannot be counted, or with `--format pst` when the run downloads, without `--no-download` or `--no-wait`, and the export lists a part beyond the report), an operation `operation list --resolve` could not read, or a list `case record` could not read to its last page | The command's normal envelope, plus `"outcome": {"code": "Incomplete", "reasons": [ … ]}`. Each reason is `{"code", "message"}`; an operation gives `OperationPartiallySucceeded`, `OperationFailed`, `OperationSubmissionFailed` or `UnknownStatus`, whose message is fixed text with the status and `resultInfo`'s numeric `code` and `subcode`, never Graph's message or an unknown status. When Graph gave a message, `operation get` adds that it is in the record's `resultInfo`, which `--wrap-untrusted` wraps; `download`, `estimate`, `report` and `export create`, which do not print the record, add `see purview operation get <case> <op> for Graph's message` with the two ids. The envelope is printed whole even under `--results-only` |
| 5 | Wait deadline reached | The wait of `--after-running`: `{"caseId", "waitingFor", "elapsedSeconds", "resume": [ … ], "error": {"code": "WaitTimeout", …}}`, with nothing sent. Operation waits: `{"caseId", "operationId", "status", "elapsedSeconds", "resume": [ … ], "error": {"code": "WaitTimeout", …}}`. Case-close waits: `{"caseId", "caseStatus", "elapsedSeconds", "resume": ["purview case get <case>"], "error": {"code": "WaitTimeout", …}}` |
| 130 | Interrupted (Ctrl-C) while waiting or downloading (`download`, `operation get --check`, and the download of `estimate`, `report` and `export create`) | As exit 5, with code `Interrupted`. `download` alone prints `results` and `count` for the files already published, with `error` beside them, whole even under `--results-only` (section 3.5) |

`resume` names the account the command ran as (`purview --account=<email> …`, attached so that a name beginning with `-` stays a value), so that it
resumes as the same identity whatever the default is then. It lists only commands that exist
in the running release: `purview operation get <case>
<op> --wait` from v0.1; `--check` added from v0.2; then `purview download <case> <op>`, which
skips files already downloaded and verified (section 4.7).

Human output for 3, 4, 5 and 130 goes to stderr, apart from tables already written to stdout.

### 3.4 Keys

- `<case>`: a case id (globally unique identifier, GUID) or an exact `displayName`. Names are
  not unique (Observed). Name matching covers every status, compares the whole name with
  case, and needs the case list to reach its last page. Several matches fail with
  `AmbiguousCase`, listing id, status and creation date but not the name; none fails with
  `CaseNotFound`. A name match prints `notice:` on stderr with the id it matched, except in a
  write command, which writes no such notice during preflight and states the match in its
  plan's preflight instead (section 6.2). An id is
  used as given, with no read of the case: a command that reads below the case gets Graph's
  answer to that read. `case get` reads a matched case again by its id, so a name and an id
  give the same record. Diagnostics never repeat the argument, a name or other tenant text.
- `<search>`: a search id or an exact display name within the case, with the same ambiguity
  rule (`AmbiguousSearch`, or `SearchNotFound`).
- `<op>`: an operation id, 32 hexadecimal characters with no hyphens (Observed).

### 3.5 Commands

#### `purview version` (local)

Prints `purview <version> <commit> <target>`.

#### `purview auth login` (auth)

Flags: `--client-id`, `--tenant-id` (env `PURVIEW_CLIENT_ID`, `PURVIEW_TENANT_ID`),
`--browser`, `--read-only`.

1. Sign in for Graph with the scopes in section 5.1. The default flow is device code;
   `--browser` uses the authorization code flow with Proof Key for Code Exchange (PKCE) on a
   loopback address.
2. Redeem the refresh token for the download token, to prove download consent.
3. Store both tokens in the operating-system credential store.

If step 2 fails with `AADSTS65001`, login still succeeds, with a warning naming the missing
grant. Download commands then fail with `DownloadNotConsented` until `auth refresh` succeeds.
`--no-input` refuses login before any network call.

JSON: `{"account", "upn", "tenantId", "clientId", "graphScope", "downloadReady"}`.

#### `purview auth refresh` (auth)

Redeems the stored refresh token for both resources, with the scopes already stored. It
never narrows or widens scopes; sign in again with `auth login` (with or without
`--read-only`) to change them, as `entra` requires for narrowing. A Graph response whose
permissions differ from the stored set is refused and nothing is stored (section 4.5); the
error names neither set. It
succeeds only if both redemptions and every credential-store write succeed. Each result is
stored before the next step: if the download redemption fails with `AADSTS65001`, the Graph
rotation stays stored, the refused download entry is removed from the store, and the
command exits 1 with `DownloadNotConsented`. Only `auth login` treats that refusal as a
warning.

JSON: `{"account", "graphExpiresAt", "downloadExpiresAt", "graphScope"}`.

#### `purview auth status` (read)

Calls `GET /security/cases/ediscoveryCases?$top=1` to prove the Graph token and the Purview
role. It reads the download token's expiry from local metadata and never sends that token.

Output: account, tenant, scopes, both expiries, `purviewRole: ok | denied | unknown`. JSON
also has `access`, the kind of session the stored credential records (`read-write`,
`read-only`, or `null` for a credential that records none, section 5.1), which is what the
write commands go by. When the session is read-only and the Graph scope still lists
`eDiscovery.ReadWrite.All`, the text form adds one line under the scope: `Session:
read-only. The token also carries eDiscovery.ReadWrite.All because the app is consented for
it; purview refuses every write in this session.` A read-only sign-in was given both
Graph eDiscovery permissions (Observed, `docs/api-notes.md`), and a field tester stopped
to ask whether the read-only sign-in had worked (Observed, #73). A 403
means `denied`; any other failure of the read means `unknown`; each exits 0. A Graph token
that cannot be had (the identity platform refuses the refresh, or the refreshed credential
cannot be stored) is an error, exit 1, so that a check of the exit code alone sees a broken
sign-in. That a missing role gives 403 is an Assumption, checked in PR 1.4.

#### `purview auth list`, `purview auth logout` (local)

As in `entra`. `auth logout` takes no flags of its own; the global `--account` names the account to remove.

#### `purview kql [query flags]` (local)

Builds the Keyword Query Language (KQL) string, parses it with the guard's parser (section
6.3), and prints the string, the per-leaf classification and the verdict. Exit 0 if the
query is narrowed, exit 1 with `GenericQuery` or `KqlNotUnderstood` otherwise. `kql` takes no
override flag: it reports what the guard would decide.

Output (settled in PR 1.6). The table has the columns `COLUMN`, `FIELD`, `VALUE`, `NEGATED`,
`CLASS` and `RULE`, between a `kql:` line and a `verdict:` line; `--plain` prints the rows
only. JSON `results` is `{"kql", "narrowed", "unnarrowedAt"?, "leaves": [{"column", "field",
"value", "quoted", "negated", "class", "rule", "reason", "tokens"?}], "near"?: [{"column",
"within", "operands", "excluded"}]}`; `near` lists each `NEAR(n=N)` pair by the column of
`NEAR`, its distance, its operands' columns and whether it is under an odd number of
`NOT`s, and is absent from a query without one
(settled in the NEAR PR, #127). With a pair, the table adds a `note:` line for each, as
the plans word it, and one saying that `NEAR` is accepted only on a search with named
sources. A query that is not
narrowed prints the same report, then fails: in a table the report is on stdout and
`Error: …` on stderr; under `--json` one document holds `{"analysis": …, "error": …}`,
whatever `--results-only` says, as exit 3 does for a plan. The error names the column of a
branch that is not narrowed. `KqlNotUnderstood` has no report. `kql` reads `config.json`
for `guard` only after the query flags are checked, and never signs in.

Query flags (shared with `search create`):

| Flag | KQL |
|---|---|
| `--term TEXT` (repeatable) | each quoted, all ORed. A `"`, a `*`, a web address (`http://` or `https://`), or a control or invisible character inside a term is refused |
| `--participant ADDR` (repeatable) | `participants:ADDR`, all ORed. Each must be a full address (section 6.3) |
| `--since YYYY-MM-DD` | `sent>=YYYY-MM-DD` |
| `--until YYYY-MM-DD` | `sent<=YYYY-MM-DD` |
| `--kind email\|teams` | `kind:email` or `kind:microsoftteams` |
| `--exclude-from ADDR` (repeatable) | `NOT from:ADDR`, each ANDed |
| `--exclude-copilot` | `NOT itemclass:IPM.SkypeTeams.Message.Copilot*`: asks Purview to leave out Microsoft 365 Copilot conversations (Docs; not yet Observed, #34) |
| `--only-copilot` | `itemclass:IPM.SkypeTeams.Message.Copilot*`: asks for Copilot conversations only (Docs; not yet Observed). Conflicts with `--exclude-copilot` and with `--kind email` |
| `--kql KQL` | raw query; conflicts with the eight flags above |
| `--agreed-term TEXT` (repeatable) | no change to the KQL: a phrase the requester agrees is a name counts as specific for this command, and may be given with `--kql`. `kql` shows the resulting classification in its analysis. A write command lists it in its plan, and `search create`, `report` and `export create` also record it in the description they send. A term in `guard.generic_terms` still wins: `kql` classifies it as `generic` under rule 1 (`in guard.generic_terms`), and a write plan says the agreement was overridden |

The builder's local verdict runs before sign-in. A query that arrives from the service (an
existing search) can only be checked after it is fetched (section 6.4).

The groups are ANDed, in the order of the table:

```text
("orders-api" OR "orders_export_bucket") AND (participants:alex@contoso.example OR participants:sam@contoso.example) AND sent>=2025-01-01 AND NOT from:noreply@notify.example
```

The forms `participants:`, `from:`, `NOT from:`, `sent>=`, `sent<=`, `kind:email`,
`kind:microsoftteams`, quoted phrases and nested parentheses were accepted at search creation
(Observed). The other forms in the grammar of section 6.3 (`to:`, `cc:`, `bcc:`, `subject:`)
are standard KQL (Docs) and have not been observed.

#### `purview case list` (read)

Flags: `--status active|closing|closed|all` (default `all`), `--name SUBSTR`,
`--created-before DATE`, `--created-after DATE`, `--mine`.

- `--name` is a case-insensitive substring match, applied on the client.
- `--created-before` and `--created-after` are inclusive and compare UTC dates.
- `--mine` keeps cases whose `createdBy.user.id` equals the stored `oid`, or, when the id is
  absent, whose `createdBy.user.userPrincipalName` equals the stored `upn`,
  case-insensitively.

- A case without `createdDateTime` is left out when either date flag is given.
- When the sign-in recorded no `upn` (the observed id token had none), `--mine` compares
  `createdBy.user.userPrincipalName` with the account key.
- The observed tenant's case records carried no `createdBy` at all, in the list or a single
  `GET` (Observed, PR 1.4), so `--mine` matched nothing there; when no case read has
  `createdBy`, the command says so on stderr. Section 3.5's `case close` check on
  `createdBy` meets the same gap: in PR 2.6 the case record still had no `createdBy`
  (Observed), so in practice the check is met by `naming.marker` in the description.

Columns: `ID`, `NAME`, `STATUS`, `CREATED`, `AGE (DAYS)`, `CREATED BY`. Rows with a missing
id or name are shown with `?` and counted in a stderr warning; they are not dropped. `AGE
(DAYS)` is whole days since `createdDateTime`; `CREATED BY` is the creator's user principal
name, else their display name. JSON `results` is the list of Graph's records as they came.
A list that stops before its last page (a repeated paging link, or 200 pages) is shown with
a warning.

#### `purview case get <case>` (read)

The full case, with the original JSON preserved in `--json`.

#### `purview case record <case>` (read)

Flags: `--markdown`. A read-only scope record of a case, for handing over with an
investigation or a data subject access request export (#129). Nothing is downloaded and
nothing is sent but GETs. The record never claims coverage or a match that its evidence
does not support: what it cannot show is `null` in JSON and "unknown" in the human and
Markdown views.

- The case is matched as `case get` matches it. Graph's own message in a failed read of
  the case is left out of the error, which keeps Graph's code, status and support
  identifiers: the message can quote tenant text. A read of the case answered with
  another case fails with a fixed message that names neither id.
- Every list (searches, source lists, operations, hold lists) is read through paging
  links to that list alone: a link to any other path, or one that is malformed or off
  the Graph origin or base path, stops the list there, keeps the pages already read
  (the page that carried the link included), and is `ListIncomplete`. A case or search
  given by name is matched, by every command, against its own list read the same way,
  and a refused link fails the lookup.
- Its searches are listed; for each, the three source lists are read to the last page,
  through paging links to that list alone, and the intended list in its description is
  read with `sources::find` and compared with `additionalSources` as the action
  preflight compares them. `intendedSourcesState` is `listed`, `malformed`,
  `tenantWide` or `unlisted`. `tenantWide` needs what the action preflight needs of a
  search over every mailbox: a description that is a string or `null` and holds no list,
  the scope `allTenantMailboxes`, and every source list read and empty. Any other search
  without a list, including one whose description is absent or not a string, or whose
  source lists were not read to their end, is `unlisted`.
- Each intended source's address or URL is `namedSource`, and so is each additional
  source's (`email`, or `site.webUrl`), which `--wrap-untrusted` wraps: both are tenant
  text. Graph's source records are not printed whole.
- `teamsCoverage` says what the search covers of Teams, in the words of the action
  plans' channel warning, only when its scope and sources are verified as the action
  preflight verifies them: `tenantWide`, or `listed` with the scope
  `allTenantMailboxes`, empty custodian and non-custodial lists, and additional sources
  equal to the list. A search over teams alone searches no one-to-one or group chats
  (Derived, #89: chats are held in people's mailboxes, and a team names only its group
  mailbox). An
  unverified search, or a query that cannot be parsed, gives "unknown: …";
  `excludesTeams` is `null` for a query that cannot be parsed.
- The operations are listed and each is read, as `operation list --resolve` reads them,
  so that an item report and an export are told apart (Observed: the list shows both as
  `exportResult`).
- Graph's operation records do not name their search (`$expand=search` is refused,
  Observed). An operation is put under a search only through its report already in the
  data directory, found as `parse <case> <op>` finds it. The Summary must give a `Job ID`
  equal to the operation's id: the Summary files of estimates and other reports read in
  field use carried it, and it always equalled the operation's id (Observed, #140). A
  missing or blank one is `noJobId`. A report with more than one Summary file is
  `severalSummaries`. Then exactly one listed search must have the Summary's `Search
  Name` and `Query`, compared with surrounding white space removed. A listed search
  whose `displayName` is missing or not a string, or a search of that name whose
  `contentQuery` is missing or not a string, cannot be ruled out, and no operation is
  matched (`searchNotRuledOut`). A Summary that gives `Job ID`, `Search Name` or `Query`
  more than once with different values is `summaryConflict`.
  That the Summary gives the query as the search's `contentQuery` is an Assumption; when
  it does not, the operation is listed as not matched (`queryDiffers`). When the search
  list was not read to its end, no operation is matched (`searchListIncomplete`), since
  a match cannot be shown to be the only one.
- An estimate shows Graph's item count and size, how many locations its Locations file
  lists and how many had hits, `collection` and the failed locations, as `operation get
  --check` reads them. `locationCount` is `null` without a Locations file, without its
  `Location` column (every row is then discarded), with a row dropped for an empty
  `Location`, or with two Locations files; `locationsWithHits`, the rows that did not
  fail with a `Count` above zero, is also `null` without the `Count` column, when a row
  has no `Status`, or when a row that did not fail has no readable `Count`. A failed
  location, failed in Locations or, for an estimate, with a Statistics error, is never
  counted as a hit, whatever its `Count`, and appears under the failed locations. Each failed location's name and
  subtype are under `location`, which `--wrap-untrusted` wraps. Locations rows are not
  listed: a search over every mailbox has thousands.
- An operation not matched carries `unmatchedReason`: `notAReport`, `noLocalFiles`,
  `localFilesUnusable`, `noJobId`, `jobIdUnreadable`, `otherOperation`, `noSearchName`,
  `noSearchWithName`, `queryDiffers`, `severalSearches`, `searchListIncomplete`,
  `searchNotRuledOut`, `severalSummaries` or `summaryConflict`. `noLocalFiles` is given only when the
  operation's download directory does not exist; a link, a file in its place, or a
  directory with no report that reads is `localFilesUnusable`. Both carry the `purview
  operation get <case> <op> --check` command, with `--wait` before `--check` for an
  operation that is `notStarted` or `running`.
- An operation that cannot be read is `OperationNotRead`; the reason says that it may be
  an item report or an export only when the list gave the action both share.
- The custodian, non-custodial data source and legal hold lists are counted, each read to
  the last page; `holds.none` is false when any page read holds an entry, even when
  another list was not read; otherwise null when any list was not read to its end, and
  true when all three were read and are empty.
- `notes` are fixed statements of what the record cannot show: that a search over every
  mailbox is not shown to cover channel posts unless a team was named (Observed, #80,
  #89), that a query without `kind:email` or `kind:microsoftteams` can match both mail
  and Teams messages and that its sources decide which it searches (Derived from the
  `kind` restriction, section 6.3, and the channel warning), that an operation not
  matched has no local evidence that ties it to one listed search, and that the record
  does not show approvals. When the search list was not read to its end, a fifth note
  says that an unmatched operation may belong to a search not listed and that a match
  is not shown to be unique.

`--json` prints `{"results": {"case", "searches": […], "unmatchedOperations": […],
"holds": {…}, "notes": […]}, "count": 1}`; each search keeps Graph's fields and adds
`excludesTeams`, `teamsCoverage`, `intendedSourcesState`, `intendedSources`, `sources`,
`sourceDifferences` and its matched `operations`. Exit 4 when a list did not reach its
last page or an operation could not be read: the envelope is printed whole, with
`outcome: {"code": "Incomplete", "reasons": [ … ]}`, each reason `ListIncomplete` or
`OperationNotRead`, and each reason is also a `warning:` line on stderr in every format,
so that a record written to a file is not taken for a complete one.
`--markdown` prints a Markdown document with tenant text escaped, including `:`, `@`
and the `.` after `www`, so that no address in it becomes a link; it cannot be combined
with `--json` or `--plain`. `--select` is refused, since the record has several tables.

#### `purview case create --topic TEXT` (write: create)

Flags: `--name NAME`, `--requester TEXT`, `--description TEXT`, `--reuse-existing`.

Preflight (read):
1. Render `naming.case_name` and `naming.case_description` (section 5.5).
2. List all cases and find exact `displayName` matches in any status.

Then:
- **No match:** plan, approval, `POST /security/cases/ediscoveryCases`. Expect 201 and
  `status: active` (Observed).
- **One active match and `--reuse-existing`:** print it, exit 0, no write.
- **Any other match:** refuse with `CaseNameInUse`, listing id and status of each match. Two
  cases with one name, even if one is closed, would make every later name lookup ambiguous.

Settled in PR 2.2:
- The flags are trimmed; blank text, or a control or invisible character anywhere in the
  value as given, is an argument error. `naming.marker` must not be blank. The templates are rendered before the first request, so a template that uses a
  variable with no value (`{query_summary}` in `case_name`) fails before any request.
- `naming.marker` is added to the description, `--description` included, when it does not
  hold it already, so that `case close` can rely on it (section 3.5, `case close`, step 2).
- The `CaseNameInUse` message lists id, status and creation date, never the name. With one
  active match and no `--reuse-existing`, it names that flag. An entry whose name cannot be
  read (not an object, or a `displayName` that is missing or not a string) refuses the
  check, because it cannot be shown that the name is free; a `displayName` of `null` is no
  name.
- `--reuse-existing` with its one active match prints `{"applied": false, "plan": null,
  "result": <the case as Graph listed it>, "reused": true}` in the exit-0 envelope, or a
  `Reused: case <id> …` line and the record as indented JSON (as an applied write prints its
  result), and sends nothing, `--dry-run` included.
- After the 201, a status other than 201, a case status other than `active`, or a missing
  case id is a warning on stderr. `result` is Graph's record as it came.

#### `purview case close <case>` (write: state)

Flags: `--any-case`, `--wait`, `--wait-timeout DUR` (default 15 minutes), `--poll-interval
DUR`. This command ships only after PR 2.6's observation (section 11).

Preflight (read). Every step must succeed; a denied, malformed, unreadable or partly paged
response refuses with `ClosePrecheckFailed`:
1. The case is `active`.
2. Unless `--any-case`, the description carries `naming.marker`, or `createdBy` is the
   signed-in account.
3. `GET …/custodians`, `GET …/noncustodialDataSources` and `GET …/legalHolds` (Docs) each
   return an empty `value` with no `@odata.nextLink`. Any entry refuses with `CaseHasHolds`,
   listing the counts. The check depends only on whether `value` is empty, not on the shape
   of an entry.

Approval needs the case display name typed in an interactive terminal, or `--yes`. Then
`POST …/{caseId}/close`. `--wait` polls `GET` on the case until `closed`. At the deadline, or
on Ctrl-C, the command returns the case-close shape in section 3.3, with the last case status
read. If the POST outcome is unclear, the same `GET` on the case is the reconciliation: the
command reports the status it finds and exits 1 with `WriteOutcomeUnknown`. In the observed tenant some cases were in `closing` status at the time of the
snapshot (Observed); whether they were stuck there is not known.

Settled in PR 2.7:
- A case that is not active, or not shown to be the tool's, refuses with
  `ClosePrecheckFailed`; a `<case>` that names no case, or several, keeps `CaseNotFound` or
  `AmbiguousCase`. Case records carried no `createdBy` (Observed, PR 2.6), so step 2 rests
  on `naming.marker` in practice. A case allowed only by `--any-case` gets a warning in the
  plan.
- Each hold list is read to its last page through paging links to that list alone; a link
  elsewhere refuses. A failed read is described by its code and HTTP status, never Graph's
  message.
- The case and its three lists are read again after approval and before the POST, with
  the same refusals, ownership included, since a hold may be added or the marker removed
  while the person types.
- The POST has no body, and sends `Content-Length: 0` and no `Content-Type`: Graph answered
  411 to a POST without a length (Observed, PR 2.6). The plan shows `body: null`, and its
  digest covers method, path and an empty body.
- At a terminal the prompt is `Type the case name to apply (<name>): `, with the name shown
  as other tenant text is; the name typed, as Graph gives it or as shown, with surrounding
  spaces ignored, is the only answer that approves. A case whose name shows as nothing is
  confirmed by its id.
- `result` is the case as read once after the close, or, with `--wait`, the read that
  found it `closed`. A status the tool does not know ends the wait with exit 4 and
  `UnknownStatus`; a read with no status ends it with exit 1. `--wait-timeout` and `--poll-interval` need `--wait`.

Settled in the export-limits PR (backlog item F28): closing a case does not touch what this
computer downloaded for it. After Graph accepts the close, when the data root
(`defaults.data_dir`, else the platform's, section 5.4) holds `cases/<case-id>/` as a
directory, not a link, a `notice:` line on stderr names it, says whether any operation
folder in it holds an `Items.*.zip` or `PSTs.*.zip` part (message bodies and attachments) or only reports,
whose `Conversation name` column can hold the first words of messages (Observed), and gives
`trash <folder>` with the absolute path quoted for a shell; a path that does not show as it
is (a control character, say) gets no command, and on Windows, which has no `trash`, the
notice says to delete the folder in File Explorer. With no items part, the notice says only
that the folder holds files downloaded or written for the case, since `export read` output
may sit beside the reports. A case
folder with no file in any operation folder gets no notice. Only a regular file counts as an items part.
The root is read from `defaults.data_dir` alone, so a bad download limit does not stop a
close. The tool deletes nothing itself. `--out`
directories are not known to it and are not named.

#### `purview search list <case>`, `purview search get <case> <search>` (read)

Columns: `ID`, `NAME`, `SCOPE`, `CREATED`, `QUERY` (cut to 80 characters in the table; full
in JSON).

`search get` also reads the search's `custodianSources`, `noncustodialSources` and
`additionalSources`, at once, because an action on the search would also collect from them
(section 6.4). JSON puts each list read in full on Graph's record under that name, replacing
any list Graph sent inline (it sends `additionalSources` inline, Observed). A source list
that cannot be read, or that stops before its last page, is a warning, shown as `unknown`
or "N or more", and is removed from the JSON, inline value included; a token
that cannot be had fails the command before any warning. `search get <case> <name>` reads
the matched search again by its id.

In tables and record views, tenant text has registered secrets removed and URLs redacted as
in free text before it is sanitised or cut. In JSON, a string that is one URL (a
`downloadUrl`) keeps only its OData options, and a URL in other text keeps only scheme, host
and path, as in the trace (section 4.9). `--select` is checked against a list command's
columns before sign-in.

#### `purview search create <case> --name NAME [query flags]` (write: create)

Further flags: `--description TEXT`, `--allow-generic --reason TEXT`.

1. Build the KQL and run the guard (section 6.3).
2. Preflight: list the case's searches and refuse `SearchNameInUse` on an exact name match.
3. Render `naming.search_description`. With an override, it records the reason.
4. Plan, approval, `POST …/searches` with `dataSourceScopes: "allTenantMailboxes"`, which
   the type system enforces (section 7.5).
5. Compare the echoed `contentQuery` with what was sent. It was echoed unchanged (Observed);
   a difference is a warning.

Settled in PR 2.2:
- The KQL is built, and its arguments checked, before `--no-write`; the guard runs after
  `--no-write` and before sign-in, with `guard` from `config.json`.
- Preflight reads the case (`GET` on it, after the name match for a `<case>` name), refuses
  an answer whose id is not the case read, and refuses a case that is not `active` with
  `CaseNotActive`, then lists its searches. `SearchNameInUse` lists ids and creation dates,
  never the name; an entry whose name cannot be read refuses as for `case create`.
- `{query_summary}` turns a line break or tab between the query's tokens into a space and
  drops white space at either end; the query sent is the one the guard checked, unchanged.
- `--kql` is trimmed of spaces, tabs and line breaks at either end before the guard runs,
  and refused when it holds any other control or invisible character (`sent_query_text`);
  tabs and line breaks inside it separate tokens and are sent as given. Each raw `--term`,
  `--participant` and `--exclude-from` value is refused when it holds a control or invisible
  character, a tab or line break included, naming the flag and its position (`--term #2`),
  before the builder trims it, and so is the query built from them. The checks are
  `hold create`'s (`checked_query_flags`), except that `hold create` also refuses tabs and
  line breaks in `--kql`, since a hold's create must echo the query byte for byte.
- The plan warns when the query can match Teams messages and a branch of it is held only by
  two or more `participants:` restrictions on different addresses, with no `from:` and no
  specific text required with them (`kql::guard::participants_warning`, #81; each way the
  query can match is looked at on its own, up to 256 of them): the guard counts such a
  branch as narrowed, but a group chat or a channel with those participants may match too, so
  the verdict does not predict a small result. `purview kql` prints the same warning under
  its table, and so do the plans of `estimate`, `report` and `export create`. What
  `participants:` and `from:` match on Teams items has not been observed (Assumption); the
  warning gives no sender guidance until a controlled test does.
- On a search with `--person`, the plan warns when a word or phrase of the query under no
  `NOT` is, ignoring case (folded, so `ß`, `ẞ` and `SS` agree) and runs of white space, a person's `displayName`, `givenName`,
  `surname`, or given name and surname together, from the directory lookup below (#118,
  `own_name_warnings`). A search of a person's mailbox for their own name finds nearly every
  item in it: in field use, one returned about a hundred times the items of the two
  narrower searches that replaced it (Observed, #15). The warning names the term's flag
  (every `--term #N` that gives it, or `--kql`) and `--person #N`, never the term or the
  name, and suggests two
  searches: the person's mailbox with the topic terms only, and the other people's
  mailboxes for the name with the topic. A word that is part of a name, or a phrase that
  holds a name among other words, is not warned about, nor is a word with a wildcard or a
  `subject:` value. The warning covers itself only. A `--trace` file keeps only the status,
  the kept headers and the length of the directory's answer (section 4.9). A search over every mailbox is not
  checked, because the tool has no list of owners there.
- The plan warns when the query has no end date (`kql::parser::has_end_date`: every branch
  of an OR needs a `sent<=` or `date<=`, or a negated `sent>=` or `date>=`), because a later estimate, report or
  export also finds items sent after today.
- The description is `--description`, or `naming.search_description`; with
  `--allow-generic`, `Guard overridden with --allow-generic: <reason>` follows it; then
  `naming.marker` is added when it is not there already. The plan carries a warning for an
  override.
- A difference in the echoed `contentQuery` or `dataSourceScopes`, a status other than 201,
  or a missing search id is a warning on stderr; it never repeats the query.
  `result` is Graph's record as it came.

Searches over named people, teams and sites (phase 7, PR 7.1).

- **Flags.** `--person ADDRESS` (repeatable) adds that person's mailbox as a
  `userSource` with `includedSources: "mailbox"`, sent by the user's `mail`. `--with-onedrive`
  adds each person's OneDrive as a `siteSource`. `--site URL` (repeatable) adds one
  SharePoint site. Every site URL, from the command line (`SiteUrl::parse`: `search
  create`, `search source add`, `hold create`, `hold source add`) or from Graph
  (`SiteUrl::from_graph`: a `mySite`, a `site.webUrl`, a `siteWebUrl`), passes one
  allowlist on the text as given, never trimmed: `https://` in any case; a host of ASCII
  letters, digits, `-` and `.`, with no empty label and a last label that is not all digits
  (no IP address); then path segments of ASCII letters, digits, `-`, `.`, `_` and `~` only,
  with no `.` or `..` segment and no empty segment except one final `/`. A port, user
  information, `%`, query, fragment, white space, control or invisible character or any
  other character is refused before any URL parsing, so parsing cannot turn an accepted
  URL into another (`/sites/a/sub/%2e%2e` into `/sites/a`, `.<tab>.` into `..`), and the
  plan, the request body and the list hold the same text. The canonical text must then
  read back unchanged: `url` must parse it with a domain host and serialise it as it is
  (a host such as `0xc0000201` parses as an IPv4 address), and `redact::url` with a fresh
  Redactor, the display every plan and record uses, must not change it (a token-shaped
  segment would be shown redacted while the URL was sent). Secrets registered after
  sign-in cannot be checked before it; output still redacts them. A Graph URL is kept raw
  for a hold's scope and a release's preflight, so `from_graph` also needs the raw text
  shown unchanged by `redact::shown` (`…/sites/groups/` would lose its final segment as a
  group directory path; an upper-case scheme would be rewritten); one that fails leaves
  the source unestablished. A root site's `webUrl` is documented without its final `/`
  (Docs), which the display adds, so a host alone from Graph is compared with that `/`
  added and reads as the host's root; the raw value is kept for the digest.
  SharePoint site and OneDrive URLs
  are ASCII slugs of this form (Observed on one tenant's team site and OneDrive;
  Assumption beyond); a site whose URL has another form is held or searched in the Purview
  portal. A OneDrive URL (a `mySite`, a list's `onedrive` entry, a hold user source's
  `siteWebUrl`) must also be `https://<host>/personal/<one segment>` (`personal` in any ASCII case), with an optional
  final `/` (Observed on one user's `mySite`; Docs and Assumption beyond). A Graph URL that
  fails either rule is refused for `--with-onedrive` and `--onedrive` (`SourceRefused`) and
  leaves a hold's scope unestablished (`HoldScopeUnverified`). A hold's scope also needs
  each user source's `email` to pass the address allowlist (`sources::usable_address`:
  ASCII only, one `@`, a local part of letters, digits and ``.!#$&'*+=?^_`{|}~-``, a domain
  of letters, digits, `-` and `.` with at least two labels, no leading, trailing or doubled
  dot in either part, and nothing a fresh Redactor recognises); the raw value stays in the
  release's digest. The same rule applies before anything is placed: `--person`, a list's
  `mailbox` and `team` entries, and the `mail` the directory gives for a person or team
  (`sources::mail_address`), so the tool never places an address it would refuse on
  read-back. A list whose entries are not each in the form the tool writes is malformed,
  with no reading of older forms; so is a hold's list with a `site` entry that is not a
  site's root, which `hold create` never writes. Compared in one form (`sources::SiteUrl`: lower-case host,
  the path as written, a final `/` removed, a host alone as `https://<host>/`, compared
  without regard to case,
  Assumption). A search with any source must have at least one `--person` or `--team`, because a site
  source adds to the tenant-wide mailbox scope and only a mailbox source replaces it
  (`docs/api-notes.md`, PR 7.0). Each address must be a full address and none may repeat
  another, ignoring case; each URL must be of the allowed form and none may repeat another.
  These checks run before sign-in. Repeatable `--team TEAM` accepts a group object id or
  full mail address, with case-insensitive duplicates refused. As in a hold's list, two
  mailbox or team entries that give one address, ignoring ASCII case (a `--person` and a
  `--team` whose mail is that address), are a repeat (`Intended::same_mail`): the
  directory's answers are refused with `SourceRefused`, in the plan and after approval,
  and a list holding such entries is malformed. A team suffices for
  `--site`. Only a person qualifies for `--with-onedrive`.
- **Text shown as sent.** Every text the tool sends, from a flag or rendered from the
  `naming` templates, must be shown by a plan as it is sent (`commands::unshown`: the
  Redactor, a fresh one, the URL display and `sanitize_multiline`, carriage returns
  aside). A token-shaped word would be shown redacted and a non-breaking space as a plain
  space; both are refused everywhere, each with its own message. The token check runs on
  the text as typed, so a token shape inside a web address's query refuses too, though
  the display would hide the query. Free text
  (`commands::check_sent_text`: `--name`, `--description`, `--topic`, `--requester`,
  `--reason` and `--agreed-term`, and the rendered names and descriptions of a case,
  search, hold, review set, item report and export) may hold a web address, which a plan
  shows redacted, its query as `?REDACTED` and a host alone with `/` (maintainer's
  decision, 15 December 2026): the check compares after the URL display on both sides, so
  only a change outside an address refuses. Queries, site URLs and ids are strict
  (`commands::check_query_shown`, `commands::shown_as_sent`): each `--term`,
  `--participant`, `--exclude-from` and `--kql` of `search create` and `hold create`, and
  the query built from them, is refused when a plan would show it differently at all, a
  web address included. Assembled text is checked whole, as sent: a description after
  `naming.marker` or the list of intended sources is added, and an item report's or
  export's description built from `--reason` and each quoted `--agreed-term`, before
  sign-in. A refusal names the flag, its position or the setting, never the value.
  `hold source add` refuses a hold whose stored query fails the strict check
  (`HoldNotAddable`).
- **Directory lookup, in preflight** (`commands/directory.rs`). Each `--person` is resolved
  to one user: `GET /users?$filter=mail eq
  '<address>'&$select=id,userPrincipalName,mail,displayName,givenName,surname` (the three
  names only for `search create`'s own-name warning; `search source add` selects
  `id,userPrincipalName,mail`), with a single quote in the address doubled as OData requires; on no match, `GET
  /users/{address}?$select=…`, which reads a sign-in name (Observed, 1 December 2026: a
  primary address that is not the sign-in name answers 404 there, and the `mail` filter
  finds it). Neither needs `ConsistencyLevel` (Observed). An alias (`proxyAddresses`) is not
  looked up: such a person is reported as not found. The lookup does not filter on
  `accountEnabled`, so a disabled user whose record still has a mail address is found
  (Derived, from the code). A person whose account was deleted is not in the directory
  and is refused as not found; the refusal adds one fixed sentence, naming no value, that
  such a person cannot be named here and that their inactive mailbox is searched in the
  Purview portal. A search over every mailbox listed no inactive mailbox, and estimates
  over one that Graph accepted as a `userSource` found no item and listed no Locations
  row (Observed, `docs/api-notes.md`, #78), so the tool offers no route to one (Derived).
  The user's object id is its identity;
  the address sent as `email` is the user's `mail`, which a read-back is compared with. Only
  with `--with-onedrive` (or `search source add --onedrive`) is `GET
  /users/{id}?$select=id,mySite` read; the OneDrive URL is always looked up, never typed.
  These reads need `User.Read.All` (Docs; Observed with the tool's own token). A read the
  directory denies (403) refuses with a message naming that permission.
  For `--team`, read `GET /groups/{id}` or page through `GET /groups?$filter=mail eq …`
  (Docs; Observed, `docs/api-notes.md`), selecting
  `id,mail,displayName,groupTypes,resourceProvisioningOptions`.
  Require one matching group with a valid id and mail, `Unified` in `groupTypes` and
  `Team` in `resourceProvisioningOptions` (Docs). A 403 names `GroupMember.Read.All`.
  Refusals identify teams by flag position, including two keys resolving to the same group.
- **Refusals before anything is sent** (`SourceRefused`). A person not found, matching more
  than one user, without a `mail`, or (with `--with-onedrive`) without a `mySite` or with
  one not of the allowed form; two `--person` values that resolve to one user; a `--site`
  that repeats another or equals a looked-up OneDrive. Each refusal names the flag and its
  position on the command line (`--person #3`, `--site #2`), never the value, in text and
  JSON alike. Graph's error text from a source POST or a directory read is not repeated
  either, since it can hold the address: an outcome shows the source's kind and position,
  the HTTP status and Graph's error code; a `search source add` that Graph refuses keeps
  Graph's code and status and replaces its message. On a directory read, `redact::url`
  withholds the `$filter` and `$skiptoken` values and every path segment after `users` that
  is not an object id. For groups it withholds the filter, the skip token and every group
  key, including object ids,
  in `--verbose` lines and in the trace's URLs. A `--trace` file keeps only the status,
  the kept headers and the length of a directory read's answer, never its body
  (section 4.9). The mail lookup reads its
  paging links only on `/users` and keeps only a row whose `mail` is the address.
- **The writes.** The search is created as today, with `allTenantMailboxes`, then each
  source is added with one `POST …/searches/{search}/additionalSources`, mailbox sources
  for people first, then teams, then OneDrives, then sites, under one approval (section 6.2). The intended list is
  written into the search's description between `[[purview-sources v1:` and `]]`: each
  entry `mailbox <object id> <mail>`, `team <group id> <mail>`, `onedrive <object id> <url>` or `site <url>`,
  separated by `; `, in send order (`sources::IntendedList::render`). A description, from
  `--description`, `naming.search_description` or `naming.marker`, that holds
  `[[purview-sources` anywhere else is refused before anything is sent. How long a
  description Graph accepts is not documented (Docs); one of about 2,600 characters,
  holding a list of 25 sources, was accepted (Observed, `docs/api-notes.md`).
- **The plan** names every source, with its kind and position, and says that until the
  first mailbox source is added the search covers every mailbox. It warns that a source
  cannot be removed. "Places no hold" stays.
- **After approval**, `search create` with named sources looks each `--person` and `--team`
  up again (with `--with-onedrive`, each `mySite` too) and refuses with `SearchChanged`,
  nothing sent, when the list built is not the plan's intended list or a lookup fails, as
  `hold create` does with `HoldChanged`.
- **The guard** on `search create --person` or `--team` follows section 6.3's named rule.
- **The result** is Graph's search record with `sourceOutcomes`: one entry per intended
  source, `{"source": "mailbox #1", "sent", "status"?, "code"?, "readBack"}`. Exit 4 when any
  source is not present, with an `outcome` reason for each. `readBack` is `unread`, never
  `absent`, when the read failed or a source that could be this one cannot be read (the
  checks of `search source add`), and the reasons advise `search source add` only when a
  complete read shows a listed source absent and none unread. When a source request did
  not succeed but a complete read shows every listed source present and no other, the
  exit stays 4 for the failed request and the last reason says nothing needs to be added.
- **`search source add <case> <search> (--person ADDRESS [--onedrive] | --team TEAM | --site URL)`**
  adds one missing source to a search whose description holds an intended list that
  contains it, under its own approval: the mailbox, or with `--onedrive` that person's
  OneDrive looked up in the directory, a team group mailbox or a site. A team lookup must
  match both the listed id and mail, including on the read after approval. The body is the list's own entry. It
  refuses a source not in the list, one a complete read shows already present, and a
  person whose `mail` in the directory is no longer the address the list holds, since that
  address may now be someone else's (`SourceRefused`); and a search with no list or a
  malformed one (`SourcesUnverified`). An additional source that cannot be read and could
  be the listed one (`sources::unreadable_for`: a site source whose URL `from_graph`
  refuses, for a listed site or OneDrive; a user source with no readable id, for a listed
  mailbox or team) leaves it neither present nor absent, and the command refuses with
  `SourcesUnverified`, in the plan and after approval, rather than add a second. After
  approval it reads the search and its sources again: a list other than the plan's, or
  the source now present, refuses with `SearchChanged`. An entry of the additional sources
  that is not an object, has no `@odata.type` or one of another type, is unreadable in the
  same way for every listed source, and so is the listed user's source with no readable
  `includedSources`. A listed OneDrive, or a listed site whose path is
  `/personal/<one segment>`, is compared with the user sources by the checks a hold's
  source check uses (`holds::onedrive_holder`): a user source whose `includedSources`
  holds `site` and whose `siteWebUrl` is that URL already covers it (`SourceRefused`,
  since adding it as a site could hold it twice); one whose `includedSources` is missing
  or unreadable with that `siteWebUrl`, or that holds `site` with a `siteWebUrl` that is
  not a OneDrive URL, may hold it and leaves it unverified (`SourcesUnverified`). Both
  apply in the plan and after approval.
  Its result is Graph's answer with `readBack` (`present`, `absent`, or `unread` when a
  source that could be it cannot be read by the same checks, or the read failed); exit 4
  when the read does not show the source present. After an unclear outcome it reads the
  sources and says whether the source is present, absent or cannot be told.

#### Actions on a search

`estimate`, `report` and `export create` take `<case> <search>`. Before planning, each runs
the action preflight in section 6.4. That preflight fetches the search, checks its scope and
sources, and puts its current KQL through the guard, with the same `--allow-generic --reason`
override as `search create`. A search the tool did not create gets exactly the same checks.

Wait flags. One Clap `TimingArgs` struct holds `--wait-timeout DUR` and `--poll-interval DUR`
(fixed interval, at least 5 s; the default is the schedule in section 4.6). Commands combine
it with one of two switches:
- actions wait by default and take `--no-wait`; their default deadline is `2h`;
- `operation get` and `case close` do not wait by default and take `--wait`; their default
  deadlines are `2h` and 15 minutes.

Also on every action: `--allow-concurrent` (section 6.7) and `--out DIR`.

**Collection check.** Each action has one check of whether every location was searched:

| Action | Evidence | Source |
|---|---|---|
| `estimate` | `Locations-*.csv` rows with `Status=Failed`, plus `Statistics-*.csv` rows with `StatType=Error` | the estimate's report zip |
| `report` | `Locations-*.csv` rows with `Status=Failed` (an item report has no `Statistics-*.csv`, Observed) | the report zip |
| `export create` | the same, from the `Reports-…zip` part of the package | the report part |

`collection` is `complete`, `incomplete` (at least one failure) or `unchecked` (evidence not
read, or the expected CSV missing from the zip). `--strict` conflicts in Clap with
`--no-download` and `--no-wait`. Under `--strict`, `incomplete` and `unchecked` both give
exit 4, with reason `FailedLocations` or `EvidenceMissing`.

#### `purview estimate <case> <search>` (write: action)

Further flags: `--no-download`, `--strict`.

1. `POST …/searches/{id}/estimateStatistics` with `{"statisticsOptions":"includeQueryStats"}`.
   Returns 202 and a `Location` header (Observed).
2. Poll (section 4.6). The last poll is a single GET of the operation, which carries the
   typed object with counts and files (Observed); there is no extra GET.
3. Unless `--no-download`, download the report zip and parse `Locations-*.csv` and
   `Statistics-*.csv` (section 4.8).

Output:
- `operationStatus`;
- `collection: complete | incomplete | unchecked`. `incomplete` means at least one location
  failed. `unchecked` means the zip was not read (`--no-download`);
- `indexedItemCount`, `indexedItemsSize`, `unindexedItemCount`;
- `mailboxCount`, Graph's own count, and `locationsWithHits`, the rows of `Locations-*.csv`
  with a count above zero (`null` when the zip was not read or the file has no `Count`
  column). They differ: one estimate's `mailboxCount` was about three
  quarters of its locations with hits (Observed, 29 November 2026), so `mailboxCount` is not
  the number of locations with hits;
- `locationsSearched`, from `LocationCount` in `Summary-*.csv`;
- `settings` (#131), from `Settings-*.csv`, absent when the zip was not read, holds
  neither a Locations nor a Statistics file (it is then not read as evidence), or has no
  such file: `premiumFeaturesEnabled`, from the row `Premium features enabled`, and
  `allPeopleAndGroups`, with `unlicensedAndOnPremisesUsers`, `guestUsers`,
  `sharedTeamsChannels` and `departedUsers`, from the rows named `"All people and groups"
  including …` (names Observed). Each is `true` or `false` as the row says, in any case,
  and `null` when the file has no such row or its value is neither. They record which
  feature set the search ran under and what "All people and groups" took in. With
  `departedUsers` true, a search over every mailbox listed no inactive mailbox (Observed,
  #78), so the setting does not bring a deleted leaver's mailbox into such a search
  (Derived).
  `operation get --check` on an estimate adds the same object to the operation's JSON
  record as `settings`, under the same rule for absence (#139); Graph's operation has no
  property of that name (Docs), and one that came under it on an estimate is replaced or
  removed, while any other operation's record is left as it came. The table does not show
  the flags;
- the 10 locations with most hits, and `failedLocations`;
- the path of every file written.

An operation can report `succeeded` while some locations failed (Observed). The command
warns about this on stderr, and `--strict` turns it into exit 4 (see the collection check
above).

Settled in PR 2.3:
- Further flags: `--allow-generic --reason`, `--allow-concurrent`, `--no-wait`,
  `--wait-timeout`, `--poll-interval` and `--out`. `--strict` and `--out` conflict with
  `--no-download` and `--no-wait`; the timing flags conflict with `--no-wait`.
- A plan whose concurrency check (section 6.7) found an estimate not yet finished is
  `blocked`: a dry run prints it with a warning per operation, and any other run fails with
  `ConcurrentOperation` before anyone is asked, unless `--allow-concurrent` is given.
- The plan warns when the query ORs two or more alternatives that hold a word, phrase or
  `subject:` value, outside a `NOT`, with the number in the widest such OR, an OR in
  brackets inside it counted by its own alternatives (`action::or_terms_warning`, #47):
  the estimate gives one total, and its files hold no count for each term (Observed), so
  one is tested with an estimate of a search whose query keeps the rest and holds that
  alternative alone. The warning quotes no word of the query. Running those estimates for
  the operator needs a search per term or a search update, which the write allow list
  does not have.
- `result` is `{"operationId", "operationStatus", "collection", "indexedItemCount",
  "indexedItemsSize", "unindexedItemCount", "mailboxCount", "locationsWithHits",
  "locationsSearched",
  "topLocations", "failedLocations", "files"}`, and `volume` and `settings` as described
  above and below: the 10 locations with most hits (at least
  one), each failed location with `sources` (`locations`, `statistics` or both), and each
  file with its path, size, SHA-256 and download status. `--no-wait` gives `operationId`,
  `collection: unchecked` and `resume`, the commands that carry on.
- A finished estimate that did not succeed, a file that cannot be downloaded, or `--strict`
  with `FailedLocations` or `EvidenceMissing`, exits 4 with the write envelope and an
  `outcome`, whole even under `--results-only`. The wait deadline and Ctrl-C, during the
  wait or the download, give the operation-wait shapes of section 3.3.
- The reason of `--allow-generic` is in the plan's warnings only; the download manifest
  does not record it yet.
- After the wait, `result.volume` holds the volume check of section 6.9: `exceeded`,
  `limits`, `over` (each limit passed, as `{"setting", "value", "limit"}`, with
  `locations` for the hits per location, and `location`, `hits`, `totalHits`,
  `locations`, `allCounted` and `shareOf` for the location share) and `unchecked`. `--no-wait` has no `volume`.
- After approval and before the send, `WriteCommand::recheck` reads the search again
  through the same checks. A scope, sources or query that no longer pass refuse with the
  check's own code; a query or verdict that pass but differ from the plan refuse with
  `SearchChanged`. A change after that read is not caught: Graph offers no conditional
  action (Assumption).
- The answer must be 202, and the operation the `Location` header names must be an
  `estimateStatistics` operation with estimate detail before any file is fetched; anything
  else is `UnexpectedLocation`.
- The concurrency check and the source lists, like every list read, refuse a paging link to
  another path (`GraphClient::list`). An operation entry whose action or status cannot be read
  counts as a possible duplicate.
- `--wait-timeout` covers the wait. The download has its own timeouts (section 4.7); Ctrl-C
  during it gives exit 130 with the time since the POST, as `operation get --check` does.
- Exit-4 reasons are redacted as the rest of the document, after they are added.
- Without `--allow-concurrent`, the recheck also lists the case's operations again. An
  error in the recheck keeps its own code, with context saying nothing was sent.
- `operation get --check` stopped by Ctrl-C resumes with `operation get <case> <op>
  --check` alone, never with `download`, which would fetch an export's item content.
- A downloaded zip's declared entry count is checked against 1,000,000 (the export cap)
  before the zip crate indexes it; a report is held to `limits.report_zip_entries` when it
  is read.

#### `purview report <case> <search>` (write: action)

Required: exactly one of `--teams-context` and `--no-teams-context` (section 6.6).
Further flags: `--name NAME`, `--no-download`, `--strict`, `--profile`.

Posts `exportReport` with `exportCriteria: searchHits`, `exportLocation: responsiveLocations`,
`additionalOptions: teamsAndYammerConversations` and `displayName` from `naming.export_name`
(the body used in the observed runs; Observed) under `--teams-context`. With
`--no-teams-context`, `additionalOptions` is left out. Graph accepted that body,
the operation read back `additionalOptions: none`, and the report held one row per
estimated item: as many mail rows as with Teams context on, about a fifth of the Teams
rows, and a Settings file showing contextual conversations off (Observed, PR 2.5).

After polling, it downloads the zip (whose `size` is real; Observed) and reports
`collection` by the report check above. With `--profile` it runs `parse profile` on the zip.
The plan carries the row-count warning in section 6.6.

Settled in PR 2.4:
- Further flags: `--allow-generic`, `--allow-large`, one `--reason` that either override
  needs and that needs one of them, `--allow-concurrent`, `--no-wait`, `--wait-timeout`,
  `--poll-interval` and `--out`, with the conflicts of `estimate`. `--profile` arrives with
  `parse profile` (phase 3).
- `displayName` is `--name`, else `naming.export_name` rendered with `{action}` `report`
  and the time preflight ends. `description` is sent only with an override, as
  `--allow-generic: <reason>`, `--allow-large: <reason>` or `--allow-generic and
  --allow-large: <reason>`.
- Changed in #45: `defaults.teams_context` no longer decides. `report` and `export create`
  require exactly one of `--teams-context` and `--no-teams-context`, checked before sign-in;
  the key is accepted in `config.json` and ignored.
- The size limit of section 6.9, against the search's latest estimate. A plan it blocks is
  shown by a dry run and refused otherwise with `TooLarge` or `VolumeUnchecked`, ahead of
  `ConcurrentOperation`.
- The concurrency check counts operations listed as `exportResult` or `exportReport`.
- After approval and before the send, the recheck of `estimate`, and the latest estimate
  read again: another estimate than the plan's refuses with `SearchChanged`, and the size
  limit applies again.
- The answer must be 202, and the operation the `Location` header names must be an
  `exportReport` operation with export detail before any file is fetched.

Settled in PR 3.2:
- `--profile` adds `profile` to the result: `parse profile` on the zip read for the
  collection check, with no filter, `defaults.top`, month buckets and no local-part
  merging. `identity` and `defaults.top` are read before sign-in only under `--profile`,
  which conflicts with `--no-download` and `--no-wait`. When the files were downloaded but
  none was read as the report zip, or that zip cannot be profiled, `profile` is `null` and
  the run exits 4 with `ProfileUnavailable`. A failed download ends the run with exit 1, as
  it does without `--profile`. `export create` has no `--profile`.
- `result` is `{"operationId", "operationStatus", "collection", "displayName",
  "teamsContext", "estimateId", "locationsWithHits", "failedLocations", "files"}`;
  `locationsWithHits` is the number of Locations rows with a `Count` above zero, `null`
  without a `Count` column. `--no-wait` gives `operationId`,
  `collection: unchecked`, `displayName`, `teamsContext` and `resume`.
- A stopped report (`--no-wait`, the wait deadline, Ctrl-C) resumes with `operation get
  <case> <op> --wait --check`, never `download`: until the wait ends, the operation the
  `Location` header named is not known to be an item report, and an export's other files are
  item content.
- `collection` and `failedLocations` come from `Locations-*.csv` alone; a Statistics file in
  a report zip is not read at all, nor are Summary and Settings, so none of them can make
  the zip unreadable, and a zip without
  Locations is not taken as the evidence. `operation get --check` reads an item report or
  export the same way.
- Reconciliation, for `report` and for `estimate`, looks for operations created from five
  minutes before the end of the reads after approval, not before the plan, so that a prompt left open
  does not widen it. A candidate's own read must answer with the candidate's id before its
  action is shown.
- Reconciliation lists operations shown as `exportResult` or `exportReport` created since
  just before the request, and reads each of the first 10 for its true action.

#### `purview export create <case> <search>` (write: action; phase 4)

Required: exactly one of `--teams-context` and `--no-teams-context` (section 6.6).
Further flags: `--name`, `--no-download`, `--strict`, `--max-items N`, `--max-size SIZE`,
`--format msg|pst` (built in PR 9.1; `--max-items` and `--max-size` are refused with
`pst`), `--include-partially-indexed` and `--advanced-indexing` (built in PR 9.8, pending
its live check; partially indexed items, below), and `--html-transcripts`,
`--cloud-attachments`, `--folder-paths`, `--condense-paths`, `--friendly-names` and
`--split-by-location` (built in PR 9.15, pending its live check; section 4.13, "Making such
an export").

Body: `exportCriteria: searchHits`, `exportLocation: responsiveLocations`,
`exportFormat: msg` (or `pst` with `--format pst`), `additionalOptions:
teamsAndYammerConversations,includeReport`
(Observed) under `--teams-context`. `--no-teams-context` sends `additionalOptions:
includeReport`, asking for the hits without the messages around them. Graph accepted it,
and the export's report held about one row per estimated item (Observed, in field use of
v0.7.1), so the flag is no longer experimental. `msg` is the default, and `pst` is offered
in report-only mode (PST export, below). `--include-partially-indexed` sends
`exportCriteria: searchHits,partiallyIndexed`, and `--advanced-indexing` appends
`advancedIndexing` to `additionalOptions` (partially indexed items, below). There is no `--no-report`: the report part of the package carries the metadata that
`export index` and `export read` join on.

`exportFileMetadata` lists two files (Observed):
1. `Reports-<case>-<search>-StartDirectExport-<export name>-<timestamp>.zip`: the item
   report layout (`Items_N_*.csv`, `Locations`, `Settings`, `Summary`), on the order of a
   megabyte.
2. `Items.1.001.<export name>.zip`: the items, on the order of gigabytes for a few thousand
   items. The `1.001` suggests numbered parts for larger exports (Derived). The tool
   downloads every `Items.*.zip` listed. A PST export lists `PSTs.*.zip` parts too (PST
   export, below); `--format pst` downloads none of its parts but the report part.

`collection` comes from the report part, by the export check above.

In the observed run, posting the export and downloading both files took about ten minutes
(Observed). The plan warns about two things. The estimate undercounts: with Teams context on,
one export held about four times the estimated count and another about fifty-two times, in
an items part about sixty times the estimated size (Observed, two runs); the context appears
to be whole days of each conversation with a hit (Derived). And the download is large: on the
order of a few hundred kilobytes per item (Derived from one run).

Settled in the export-limits PR (backlog item F24): approval is given on the estimate, so
`export create` downloads the report part first and its items parts only when the export is
within a limit the plan states.
- The report part's `Items_N_*.csv` rows are counted (one per exported file, Observed),
  Copilot conversations among them, and the `Items.*.zip` parts' sizes from
  `exportFileMetadata` are summed. A line on stderr gives both before any items part is
  fetched, and `result.items` carries `reportItems`, `copilotItems`, `itemsParts`,
  `itemsPartsSize`, `maxItems`, `maxSize` and `itemsDownloaded`.
- The item limit is `--max-items N`, else `volume.export_items_per_estimated_item` (default 10,
  section 6.9) times the latest estimate's `indexedItemCount`. With neither, no limit can be
  set, and only the report part is downloaded. `--max-size SIZE` also limits the items parts'
  total; a part with no size then stops the download. A limit is passed only above it.
- Past a limit, or when the report part cannot be counted, the items parts are not downloaded,
  `collection` still comes from the report part, and the command exits 4 with reason
  `ItemsNotDownloaded`, whose message names the counts and `purview --account=<account>
  download <case> <op>` (with `--out` when one was given), which fetches the items after the
  requester agrees. Every report part is counted and the counts added; a part with no items
  file adds nothing; one that holds an items file but does not read as an item report, one
  not downloaded and one unreadable each stop the items download.
  `volume.export_items_per_estimated_item` is read only when it sets the limit, so a bad
  value does not stop `--max-items`, `--no-download` or `--no-wait`. `--max-items` and `--max-size` need the
  download, so they conflict with `--no-download` and `--no-wait`. A stopped export resumes as
  before, with `operation get --wait --check` and then `download`, which checks no limit.
  `--check` on an export therefore prints the same count line on stderr, with a notice to
  show the counts to the requester before `download`.

Settled in the export-unique-and-size PR (#79, #15):
- After the report parts are read, the count line on stderr and `result.items` also give the
  unique items: every report part's rows keyed as `parse items` keys them
  (`report::items::Dedup`, section 4.8) into one set, with Copilot conversations left out as
  `parse items` leaves them out by default. `result.items` adds `uniqueItems`,
  `uniqueItemsReason`, `uniqueHashKeyed` and `uniqueExcludesCopilot` (always `true`);
  `copilotItems` is the Copilot rows left out. `uniqueHashKeyed` is the unique items keyed
  by a hash of their fields (rows with neither an Internet message ID nor an Immutable ID),
  `null` with `uniqueItems`; copies of one item may then count as different items, so when
  it is above zero the stderr line says the count is approximate. When the count cannot be completed, `uniqueItems` is `null` and
  `uniqueItemsReason` says why: the rows could not be counted (the same reason as for
  `reportItems`), a report part's Items file has no `Item class` column, so Copilot
  conversations cannot be left out, or the parts hold more than 2,000,000 unique items
  (`TooManyUnique`). A partial number is never shown; the rows and the limit are unchanged. `operation get --check` on an export prints the same line.
- The items limit still compares rows, not unique items. Rows measure the files the items
  parts hold, one per exported file (Observed), so they predict the download; several
  mailbox copies of one item are several files. Unique items show the requester how many
  distinct items `parse items` will find. The unique count can also fail where the row count
  does not (`TooManyUnique`), and the limit must not depend on it.
- `report` and `export create` multiply the latest estimate's `indexedItemsSize` by
  `volume.size_factor_teams_context` (default 4) when Teams context is on and the query can
  match Teams items, before comparing it with `volume.max_export_size` (section 6.9). The
  plan's preflight line gives the size, the factor, the key that set it and the scaled size.
  Otherwise the factor is 1: without Teams context the line says no export setting scales
  it, and with Teams context on a query that cannot match Teams items
  (`action::excludes_teams`, the condition under which the plan already says Teams context
  is expected to add nothing) it says the query cannot match Teams items. `TooLarge` and the
  `--allow-large` warning name the factor and the scaled size, or give the size unscaled when
  the factor is 1. A scaled size too large for a 64-bit count is shown as `more than` the
  largest one, and `scaledEstimate` is then `null`. A partial estimate whose scaled size is within the limit is still
  `VolumeUnchecked`, and its line gives the factor and the scaled lower bound, with or
  without `--allow-large`. The factor is a number from 1 to 100 with at most three decimal
  places, judged from the number's decimal text (`2.5e0` counts as 2.5), never with a float
  tolerance; a finer value such as `1.0000000005` is refused, not rounded, so that rounding
  cannot let a size pass. The scaled size is compared with the limit without saturating. The
  recheck after approval uses the same factor. There is no
  factor for the files that `--cloud-attachments` asks for: the plan warns that the size
  compared leaves them out (section 4.13).
- An export's result has `size`: `estimatedSize` (the plan's estimate, `null` when it had
  none), `estimatePartial`, `sizeFactor`, `scaledEstimate`, `downloadedSize` and `ratio`.
  `downloadedSize` is the total bytes of every downloaded file except the report parts, the zip files on disk,
  given only when `itemsDownloaded` is true and every file the operation lists has a name
  and was downloaded in the run; an entry with no name, or one that is not an object, leaves
  it `null`. `ratio` is `downloadedSize` over `estimatedSize` in hundredths, rounded half up
  in integers, given only when the estimate succeeded in full and
  its size is above zero: a partial success's size is a lower bound. A `notice:` line on
  stderr gives the same, so that the factors can be tuned from field use. `operation get
  --check` downloads no items part and gives no ratio.

Settled in PR 4.1:
- `export create` runs the preflight, the size limit, the recheck and the reconciliation of
  `report`, with the same flags (`--name`, the Teams context choice, `--allow-generic`,
  `--allow-large`, `--reason`, `--allow-concurrent`, `--no-wait`, `--no-download`,
  `--strict`, the timing flags and `--out`, and `--expect-digest` of section 6.2).
  `naming.export_name` is rendered with
  `{action}` `export`.
- The answer must be 202, and the operation the `Location` header names must be an
  `exportResult` operation with export detail before any file is fetched; anything else is
  `UnexpectedLocation`.
- Every file the operation lists is downloaded, report part first and items parts within the
  limit above, into the data directory unless `--out` is given (a directory the command creates is 0700; an existing one keeps its mode, section
  5.4). Only a file whose server name starts with `Reports-` is read: its
  `Locations-*.csv` for `collection`, and its `Items_N_*.csv` rows for the item limit. The download checks every zip's central directory, but no entry of an
  `Items.*.zip` or `PSTs.*.zip` part is read, so item content is never printed. With no
  `Reports-` file,
  `collection` is `unchecked`.
- One rule chooses the evidence files, for every action and for `operation get --check`: the
  operation's action and detail must agree (an estimate with estimate detail, an item report
  or export with export detail), else nothing is fetched: an action fails with
  `UnexpectedLocation`, and `operation get --check` leaves `collection` `unchecked`. Then, for an export, the files named `Reports-…`, and for an estimate or item report every
  file that is not a content part (`Items.*.zip` or `PSTs.*.zip`, `is_content_part`), each
  tried in Graph's order until one holds the evidence. No content part is ever read as
  evidence, and only `export create` and `download` fetch one: `estimate` and `report`
  download every file but the content parts.
- A zip may have up to 4,096 bytes after its end record and comment. The zip ends after the
  latest-ending end record whose comment ends at the end of the file or within those bytes
  (the end of the file whenever a record reaches it, as before PR 4.1), and the `zip` crate
  sees nothing after that. Every end record ending exactly there counts toward the entry
  cap, the largest count deciding, so the end record of a zip stored inside is not taken for
  the zip's own; a ZIP64 end record must lie before its locator. The one observed items part
  had 296 bytes after its end record, most of them zero, after a Zip64 end record (Observed,
  one export); its report part had none. The downloaded file, its size and its SHA-256 are
  the service's bytes unchanged.
- The entry count checked before the `zip` crate indexes a directory is a defence against an
  oversized directory, not a guarantee: a zip crafted with forged end records, or with bytes
  before it, can present a smaller count than the crate then reads, as on `main`. The count
  check after indexing still applies. Downloaded zips come only from the Purview download
  host, and the zips `parse` reads are ones the user chose, so this is left as it is.
- `result` has the keys of `report`. A stopped export resumes with `operation get <case> <op>
  --wait --check` after `--no-wait`, the wait deadline or Ctrl-C during the wait, and with
  `operation get <case> <op> --check` after Ctrl-C during the download. Either fetches only
  the report part; `download <case> <op>` then fetches the items when the operation is known
  to be the export.
- From PR 4.1, `estimate` resumes the same way. `operation get --wait --check` reads the
  operation's own action and fetches only that action's evidence file (an estimate's report
  zip; an export's `Reports-` part), where `download` would have fetched every file of
  whatever operation the `Location` header named. The volume warning is not repeated by the
  check.

PST export (phase 9, issue #60). PR 9.1 built what follows in report-only mode: the flag,
`ExportFormat`, the plan, `is_content_part`, the readers' refusals and the report-only
gate. PR 9.0's live check has not been done, so nothing below is Observed for an export
made by the tool, and the rule that lifts report-only mode is still designed.

- **Graph (Docs, "ediscoverySearch: exportResult" and "ediscoverySearchExportOperation
  resource type", read 13 December 2026).** `exportFormat` is required and takes `pst`
  ("Individual .pst files for each mailbox"), `msg` ("Individual .msg files for each
  message") or `eml`, which is deprecated ("Going forward, use either `pst` or `msg`").
  `additionalOptions` is required and takes `none`, `teamsAndYammerConversations`,
  `cloudAttachments`, `allDocumentVersions`, `subfolderContents`, `listAttachments`,
  `htmlTranscripts`, `advancedIndexing`, `allItemsInFolder`, `includeFolderAndPath`,
  `condensePaths`, `friendlyName`, `splitSource` ("Organize data from different locations
  into separate folders or PSTs") and `includeReport`; the values from `htmlTranscripts` on
  are returned on a read only with `Prefer: include-unknown-enum-members`. `advancedIndexing`
  needs `exportCriteria` to include `partiallyIndexed`. The request also takes
  `cloudAttachmentVersion` and `documentVersion`. `exportSingleItems` is a property of the
  operation, not a request parameter, and is not sent. No `exportStructure` appears on
  either v1.0 page. The documentation's PST examples send `pst` with `htmlTranscripts, splitSource, includeFolderAndPath, condensePaths,
  friendlyName` and with `splitSource` alone; none sends `pst` with
  `teamsAndYammerConversations,includeReport`, the tool's body. That Graph accepts the
  tool's body with `pst` is Not checked.
- **What a PST export holds (Observed, one export not made by this tool (Derived: the
  tool asked only for `.msg` then); `export index` below).** A `PSTs.001.<export name>.zip` part holds
  `Exchange/<mailbox>.001.pst` files; the same export's `Items.1.001.<export name>.zip` part
  held only a Teams transcript; the report part's `Target path` puts each mail item inside
  a `.pst` in the `PSTs.` part. Learn's enum text says "Individual .pst files for each
  mailbox", but how many `.pst` files one mailbox's mail fills is Not checked: the `.001`
  in the observed names suggests numbered files (Derived). PR 9.0 records it for the
  tool's body only, which does not send `splitSource`; nothing here is claimed for other
  options.
- **Flag.** `export create --format msg|pst`, default `msg`. There is no `PURVIEW_*`
  variable and no `config.json` default: like the Teams context choice (section 6.6), the
  format belongs to one export, and no action flag has a `PURVIEW_*` variable: the
  variables belong to the global flags (section 3.1) and to `auth login`'s `--client-id`
  and `--tenant-id` (Derived, from the code). `ExportResultRequest.export_format` is
  `ExportFormat`, which serialises only as `msg` or `pst` (section 7.5); `eml` is never
  sent. The rest of the body is unchanged.
- **Plan.** Shows the format. With `pst` it adds: "Mail is delivered as .pst files in PSTs.*
  parts. export index, export read and export attachment do not read PST
  parts; open them in a mail client, or export again with --format msg to read items here."
  The size check, the Teams context choice and its growth warnings are unchanged. Until PR
  9.0 lifts the report-only rule below, the plan says the mail parts are not downloaded and
  gives `purview download` for them, and does not mention `--max-items` or `--max-size`.
- **Downloads.** `action::is_items_part` becomes `is_content_part`: today's rule exactly (a
  server name starting `Items.` and ending `.zip`, in any ASCII case, so `Items.zip` and
  `Items..zip` stay excluded), or the same rule with `PSTs.` in place of `Items.`. The
  exclusion asks for nothing between prefix and suffix; recognising a part as a PST
  export's (`is_pst_part_name`) may still ask for a non-empty middle. The export's second fetch
  already covers every file that is not a `Reports-` file (`beyond_report`), so the item
  and size limits already apply to a `PSTs.` part (Derived, from the code); the change makes
  `Keep::NoItems` refuse a `PSTs.` part too, and makes `case close`'s notice count one as
  message content. The download, manifest and collection check are unchanged.
- **Item limit.** The report part's rows are still counted against the item limit before any
  content part is fetched. In the PST export first observed, each mail item had a row whose
  `Target path` lay inside a `.pst`, so rows still predict items (Derived), though not files:
  a PST part holds a few `.pst` files, not one file per item. Until PR 9.0 observes a PST
  export made by the tool, `--format pst` downloads the report part only and exits 4 with
  `ItemsNotDownloaded`, whose message gives `purview download <case> <op>`, as issue #60
  proposes; `--max-items` and `--max-size` are refused with `--format pst` until then, so
  no limit can be mistaken for permission. Refusing the flags is not enough on its own:
  today the gate falls back to `volume.export_items_per_estimated_item` times the latest
  estimate's count (`items_gate`, `commands/report.rs`), and an export with no gate keeps
  every part (`Keep::Every` in `ActionRun::after_send`, `commands/action.rs`). So in
  report-only mode the export always carries a gate, built by its own constructor
  (`ItemsGate::report_only`), whose `refusal` gives `ItemsNotDownloaded` whenever a part
  beyond the report exists, before it looks at any limit; neither the estimate, the
  `volume` settings nor anything else can open the second fetch. Since that gate sets no
  item limit from the ratio, `volume_use()` (`commands/report.rs`) returns
  `VolumeUse::ExportSize` in report-only mode, as it does today with `--max-items`, so an
  invalid `volume.export_items_per_estimated_item` does not refuse a report-only PST
  export before its gate; today it returns `VolumeUse::Export` for any downloading export
  without `--max-items`. PRs 9.0 and 9.15 lift this together, if the rows hold and the options
  do what they say (decided 29 December 2026; every "until PR 9.0" about this rule means both).
- **Readers.** `export index` and `export read` keep refusing a PST export's parts and report
  with `PstPart` (exit 1, before any record is written; shipped in #119 and #123). Its
  message (`export::index::pst_export`) names `export attachment` beside `export index` and
  `export read` as readers of `.msg` exports only, and changes from "export create, which
  always asks for .msg" to naming `export create --format msg`. `export attachment` opens its zip through
  `export::index::Parts`, as the other two do, so that it sees the `manifest.json` beside
  it, and gains two refusals, both before it reads any entry: a zip that
  `export::index::refuse_pst_part` refuses (no `.msg` entry, and a `.pst` entry or
  a `manifest.json` listing a `PSTs.` part), and, in any zip, a mixed one included, an
  `--entry` whose name ends in `.pst` in any ASCII case, since `refuse_pst_part` accepts a
  zip that holds any `.msg` and `export attachment` today reads whatever entry it is given.
  The `.pst` `--entry` refusal has its own `PstPart` message, saying that the entry given is
  a PST file, which `export attachment` does not read, since the zip may be a `.msg` export's.
  The refusals name no file. No reader parses a PST, and none decompresses a PST export's
  `.pst` entry; `export document` (PR 7.2) writes out a user's own `.pst` document
  (`SharePoint/Items/<32 hex>.pst`) as it writes any document, without parsing it.
  The zip refusals read only entry names; the report refusal of `export index` and `export
  read` reads the report's `Target path` column (`export/index.rs`), as today.
- **Out of scope here.** `--include-partially-indexed` and `--advanced-indexing` (issue #60)
  are a separate item, PR 9.8 (partially indexed items, below), built pending its live
  check, since what partially indexed items add to a report's rows is not observed.
  Further `additionalOptions` values come only as each is observed, but for those of section
  4.13, "Making such an export".

Settled in PR 9.1:
- Without `--format`, or with `--format msg`, the body, the plan and its digest are as
  before. The `.msg` plan shows its format as it did, in the effects (".msg files") and the
  body's `exportFormat`. A `pst` plan adds the preflight line `export format: pst
  (exportFormat pst)` and the warning above, and its effects say that mail comes as `.pst`
  files in `PSTs.*` parts and that only the report part is downloaded.
- `--max-items` or `--max-size` with `--format pst` is refused in `cli` before sign-in,
  naming the flags only. An unknown `--format` value is Clap's error, without the value.
- The report-only gate's plan line names `purview download <case> <op>`; the
  `ItemsNotDownloaded` reason after the export names the full command, as for a `.msg`
  export over its limit. `result.items.maxItems` is `null`.
- `export attachment` refuses an `--entry` ending in `.pst` before it opens the zip, then
  opens the zip through `export::index::Parts` and refuses a PST export's part, both before
  it reads an entry. A `manifest.json` beside the zip that cannot be read is a warning on
  stderr, as in `export index`.

Partially indexed items (issue #60, PR 9.8; built, pending its live check). Nothing below
is Observed for an export made by the tool.

- **Graph (Docs, "ediscoverySearch: exportResult").** `exportCriteria` takes `searchHits`
  and `partiallyIndexed`, sent together as `searchHits,partiallyIndexed`; `advancedIndexing`
  in `additionalOptions` needs `partiallyIndexed`. An add to a review set with
  `itemsToInclude: searchHits,partiallyIndexed` succeeded (Observed, PR 10.0); that an
  export takes the same two-valued string is Derived from it and the Docs.
- **Flags.** `--include-partially-indexed` sends `exportCriteria:
  searchHits,partiallyIndexed` in place of `searchHits`. `--advanced-indexing` appends
  `advancedIndexing` to `additionalOptions` (`teamsAndYammerConversations,includeReport,
  advancedIndexing` or `includeReport,advancedIndexing`) and is valid only with
  `--include-partially-indexed`: alone it is Clap's error (`CommandFailed`, exit 1) before
  sign-in. Both work with `--format msg` and `--format pst`. One type,
  `model::requests::ExportOptions`, makes both values (section 7.5), so `advancedIndexing`
  cannot be sent without `partiallyIndexed`. Without the flags the body, its bytes and the
  plan's digest are as before.
- **Size.** With the flag, the size compared with `volume.max_export_size` is the latest
  estimate's `indexedItemsSize` plus `unindexedItemsSize`, both properties of an estimate
  (Docs), scaled by the Teams context factor as before, as `review-set add
  --include-partially-indexed` does (`report::latest_estimate` with `unindexed`). An
  estimate without `unindexedItemsSize` cannot be compared (`VolumeUnchecked`, unless
  `--allow-large`). The recheck after approval reads the estimate by the same rule, and
  another size than the plan's is `SearchChanged`. `result.size.estimatedSize` is that sum,
  and the stderr line after the download calls it the estimate's "indexed and partially
  indexed size".
- **Item limit.** The default item limit is still `volume.export_items_per_estimated_item`
  times `indexedItemCount`, which does not count partially indexed items, so it may be low
  (Derived). When that default applies (the run downloads, no `--max-items`, not
  report-only), the plan warns so and names `--max-items`, which replaces it.
- **Plan.** A preflight line gives `exportCriteria`, `additionalOptions` and
  `exportLocation` as sent, and says the size compared is `indexedItemsSize` plus
  `unindexedItemsSize`. A fixed warning says that what partially indexed items add to the
  report's rows and the items parts, with advanced indexing on or off, is Not checked. The
  export warning names the indexed item count and the size with partially indexed items.
- **After the export.** When the operation succeeded, in full or in part, and before any
  file is fetched, it must echo what was sent (`action::ExportEcho`), each value a string
  compared as a set through `wire::option_set`, which keeps every member of a list
  (`none`, `0` and an empty member included), so `searchHits,partiallyIndexed,none` is not
  the criteria sent. An export with any other status (failed, `submissionFailed`, or one
  the tool does not know) is not checked: it keeps its own failure and exit 4, and
  downloads its report part only, since its options were not checked.
  - Another `exportCriteria` or `exportLocation`, or one absent or not a string, is not
    the export sent: `UnexpectedLocation`, exit 1, nothing downloaded.
  - Values from `htmlTranscripts` on, `includeReport` and `advancedIndexing` among them,
    are returned only with `Prefer: include-unknown-enum-members` (Docs), which the tool
    does not send; its effect on this route is not observed. So `additionalOptions` is
    `verified` when it is the set sent, or that set with its one such value
    (`includeReport`, always sent) replaced by `unknownFutureValue` or left out, which can
    stand for nothing else. The hand-written fixture `operation-exportresult-succeeded.json`
    echoes `teamsAndYammerConversations` without `includeReport`, so both shapes are
    accepted (Derived from the fixture and the Docs; neither checked live).
  - Under `--advanced-indexing` two such values are sent, and one `unknownFutureValue` in
    their place, or both left out, cannot show whether both were applied: `unverified`.
    Any other `additionalOptions`, one of the two left out among them, is `mismatch`.
  - An `unverified` or `mismatch` export downloads its report part only, through the gate
    `ItemsGate::report_only_because`, and when it lists other parts exits 4 with
    `ItemsNotDownloaded`, whose message gives the reason and `purview download <case>
    <op>`. The plan under `--advanced-indexing` warns that this may happen.
  - Under `--no-download` nothing is fetched, but an `unverified` or `mismatch` export that
    lists parts beyond the report still exits 4 with `ItemsNotDownloaded`, whose message
    says its items were not checked against the options sent.
  - The result's `optionsEcho` is `verified`, `unverified` or `mismatch`. An export without
    the flag, or one of PR 9.15's (section 4.13), is not held to its echo, as before, and has
    no `optionsEcho`.
- **Stopped and resumed.** `--no-wait`, the wait deadline and Ctrl-C end before the check;
  their documents carry `sent` (`exportCriteria`, `exportLocation`, `additionalOptions`), or
  a `Sent:` line on stderr in human output. `operation get` (and `--check`) on an export
  whose `exportCriteria` includes `partiallyIndexed` adds `optionsEcho` from the record
  alone, with nothing to compare it with (an `Options echo` line in human output, where a
  non-string `additionalOptions` shows as `(unreadable)`): `unverified` when
  `additionalOptions` holds `unknownFutureValue` or is not a string, else `read` (the criteria, location and options
  are Graph's own, in the record). `download` is the operator's explicit command and checks
  nothing.
- **Live check (PR 9.8, not done).** On a small named search over a consenting mailbox
  whose estimate has partially indexed items: whether Graph accepts the body with and
  without `advancedIndexing`; what the finished operation echoes for `exportCriteria` and
  `additionalOptions`, without the `Prefer` header; what partially indexed items add to the
  report's rows and the items parts, with advanced indexing on and off; and whether the
  default item limit stops the items download. Until then the plan's warning stands.

#### `purview operation list <case>` (read)

Flags: `--action estimate|report|export|any`, `--status S`, `--resolve`.

The list response has base fields only, and it shows an `exportReport` operation with
`action: exportResult` (Observed). So without `--resolve`:
- the `ACTION` column shows `exportResult?` for any entry whose action reads `exportResult`,
  with a footer explaining why;
- `--action report` and `--action export` are refused with `ResolveRequired`, because the
  list cannot tell them apart.

`--resolve` fetches each operation individually, at most 4 at a time, and reports the true
action, the counts and the files. Only entries that could pass `--action` and `--status` on
their list record are fetched, and both filters apply again to the fetched record. JSON
marks `actionSource: "list" | "get"` on each record.

A fetch that fails, a fetched record without the id asked for, or an entry with no valid
id, does not end the command (#116). The entry keeps its list record: its `ACTION` ends in
` (not read)`, and its JSON record has `resolveError: {"code", "status"}`: Graph's code and
status, `UnusableRecord` with status 0 when the fetched record is not an object or lacks
the id asked for, or `InvalidOperationId` with status 0 when the list entry's own id is
missing or invalid (that entry is not fetched).
It is kept whatever `--action` says, because its list record cannot tell a report from an
export. The other fetches go on, and the command exits 4 with the whole envelope and an
`Incomplete` outcome whose reasons are `OperationNotRead`, one per such entry, naming the
operation id when it is valid and never repeating one that is not. The table's footer
about `exportResult?` is left out under `--resolve`. A token that cannot be had (`TokenUnavailable`) still fails the command.

`--status` takes `notStarted`, `running`, `succeeded`, `partiallySucceeded`, `failed` or
`submissionFailed`, ignoring case. Columns: `ID`, `ACTION`, `STATUS`, `CREATED`, `COMPLETED`,
`CREATED BY`, `ITEMS` (an estimate's `indexedItemCount`) and `FILES`; the last two are filled
only for fetched records. The `exportResult?` footer goes to stderr, so `--plain` output
stays rows only.

#### `purview operation get <case> <op>` (read)

Flags: `--wait`, timing flags, `--check` (from v0.2).

Shows the full typed operation: file names, sizes (an estimate's `size: 0` is shown as
"unknown", Observed), `resultInfo` where present (Docs; the prototype read it), and
`downloadUrl` in JSON only. Output includes `collection: unchecked` unless `--check` is
given. `--check` downloads the evidence file into the data directory and applies the
collection check for the operation's action, taken from the single GET: the estimate's
report zip, the report zip, or the report part of a search's export. For a review set's
export it downloads the `Reports-` files and reads none (`collection: unchecked`). A later `download` reuses that
verified file instead of fetching it again. The 30-second not-found grace in section 4.6 does
not apply here: a wrong id fails at once.

`collection` is added for an estimate, item report or export only. A finished operation whose
status is not `succeeded` exits 4, with or without `--wait`. `--wait-timeout` takes whole
seconds or a duration such as `90s`, `15m`, `2h` or `1h30m`, from 1 second to 24 hours;
`--wait-timeout` and `--poll-interval` need `--wait`.

Settled in PR 2.3, and changed in PR 4.1: `--check` downloads, through the same code as
`download` and into the data directory, the files that may be the operation's evidence by
the rule of section 3.5 "Settled in PR 4.1": nothing when the action and detail disagree;
for an export the files named `Reports-` (Observed); for an estimate or item report every
file that is not an `Items.*.zip` or `PSTs.*.zip` part. It fetches and reads them one at a time in Graph's
order and stops at the first that holds the evidence, so a later file that cannot be
downloaded does not hide an earlier result. The whole listing is checked once before
anything is fetched, so every candidate that cannot be downloaded (no name, no or a
refused `downloadUrl`, a name that would collide) is reported by position even when an
earlier file settles the check.
An operation that is not finished is `unchecked`, with a notice. `--check` changes no exit
code by itself.

#### `purview download <case> <op>` (read)

Flags: `--out DIR`, `--file NAME`, `--overwrite`.

Fetches the operation again for current `downloadUrl` values, then downloads each file
(section 4.7) and prints every path written. A file already in the manifest, present, and
matching its recorded size and SHA-256 is reported as already downloaded and not fetched
again, unless `--overwrite` is given. A URL cannot be passed on the command line.

- An operation that has not finished (`notStarted`, `running`) is refused, naming
  `operation get --wait`; nothing is downloaded.
- `--out DIR` is the directory the files go to, as given. Without it they go to
  `cases/<case-id>/<operation-id>/` below the data root (section 5.4). `--file NAME` keeps
  the one file whose server `fileName` is exactly `NAME`; no match is an error that does not
  repeat the name.
- Every file is planned before any download request: its local name (section 4.7.1, made
  across all the operation's files, so `--file` gives the same name a full download does),
  and whether its target is absent, a verified download (skipped), a file to compare with
  a fresh download (below, recorded as `recovered` when they match), or anything else
  (`TargetExists` without `--overwrite`). A verified download is a file that an entry of
  this case, operation, server file name and action reaches, whose length and SHA-256 match
  the entry, whose recorded length equals Graph's current `size` when Graph gives one that
  is the file's length (never for an add), and that is not a `recovered` entry without
  `compared: true`, which an earlier release wrote without comparing. An entry reaches a
  file under its own name or under another name for the same file (`Report.zip` and
  `report.zip` on a case-insensitive file system), so another operation's file is never
  recovered as this one's; an entry of another file, or one whose file has changed, is
  `TargetExists`. A link at a target, and a link at any directory of the managed path below
  the data root, is refused even with `--overwrite`. A known size over `download.max_size`
  is refused too. Any of these refusals ends the command before a download request or a
  download-token refresh. Every comparison then runs before any new file is downloaded, so
  a comparison that refuses comes before anything is published. An operation whose
  `action` and `@odata.type` disagree about being an add to a review set (one says add and
  the other does not, or the action is missing beside an add's type) is refused with
  `FileNotDownloadable` before anything is planned, because the two decide whether Graph's
  `size` is the file's length. An add whose `@odata.type` is missing or not one the tool
  knows is refused the same way.
- An operation whose type is a review set's export and whose action is not `contentExport` is
  refused with `FileNotDownloadable` too, since the manifest records the action alone and
  its report would be read later as a search's. (Not observed from Graph.)
- A command holds an exclusive lock on the directory (`.purview-download.lock`) from
  reading the manifest to its last write, so two commands writing into one directory never
  lose each other's entries. A command waits up to 30 seconds for the lock, then fails.
- A file with no `fileName`, a `fileName` that holds a web address or a secret the
  Redactor knows, no `downloadUrl`, one that does not parse, one the host rule refuses, or a
  `fileName` whose local name cannot be made unique, is left out with
  a `FileNotDownloadable` reason, and the other files are still downloaded. Such a reason,
  or an operation that finished without succeeding (its exit-4 reason as in `operation
  get`), makes the command exit 4 after the other files are written; the envelope is
  printed whole even under `--results-only`.
- Files are fetched one at a time. A failure while fetching ends the command with exit 1;
  files already published stay recorded, and the next run skips them. A download is not
  retried automatically.
- Under `--overwrite`, the replacement is fetched and checked first. The manifest is then
  written ahead of the rename without every entry that reaches the target (under its name
  or another for the same file); if that write fails, nothing is replaced. The
  replacement's entry is written only after the rename, together with dropping any entry
  under another name that the new file now answers to (as without `--overwrite`), so a
  rename that fails leaves the old file with no entry, which the next run compares with the server's file (section 4.7,
  "Recovery"), and no reader ever finds the old file under the replacement's entry.
  Without `--overwrite`, the file is published first and recorded after.
- Ctrl-C ends the run with exit 130: the file in flight is abandoned and its temporary
  file removed, and the files already published are printed, with `"error": {"code":
  "Interrupted", …}` beside `results` under `--json`.
- JSON `results` has one object per file: `fileName` (the server name), `path`, `size`,
  `sha256` and `status` (`downloaded`, `alreadyDownloaded` or `recovered`). For an add to
  a review set and for a review set's export, `localPath` takes the place of `path`, and
  `--wrap-untrusted` wraps it. The table has
  `STATUS`, `SIZE` and `PATH`.

#### `purview parse <subcommand> <zip>` (local)

No sign-in. The kind of zip is detected from its entry names: `Statistics-*.csv` means an
estimate, an items file (`Items_N_*.csv`, or `Items_N-*.csv` as an add to a review set's
report names them, Observed, PR 10.2) without an `Items.*.zip` sibling means an item
report.

- `parse locations <zip> [--top N] [--with-hits] [--subtype primary|archive|system]`: sorted
  by `Count` descending, ties broken by `Location` ascending, then `LocationSubType`.
- `parse failures <zip>`
- `parse coverage <zip> [--also ZIP]… [--mailbox ADDRESS]… [--all] [--allow-renamed]` (#63): several estimates
  of one query, read together. Each location, keyed by location and subtype, gets
  `coverage`: `searchedInFull` when at least one run has a row for it with the status
  `Succeeded` (the only status seen beside `Failed`, Observed), no Statistics error for it, and a collection check that could be made (not
  `unchecked`), or, for the entry of a failure that names no subtype, by the rule given
  below; else `failed` when a run records a failure for it; else `notEstablished`.
  Absence from a run's failures is not evidence. Locations and subtypes are joined ignoring
  case, and a failure that names no subtype counts against every subtype of its location in
  that run. The order of the runs does not matter,
  except for which `failureMessage` and which spelling of a location and subtype are kept. Shown: the locations with a failure in at least
  one run, each `--mailbox` (compared ignoring case; one `notEstablished` entry with a null
  `subType` when no run lists it), or every location with `--all`; sorted `failed`,
  `notEstablished`, `searchedInFull`, then by location and subtype. Entries are
  `{"location", "subType", "coverage", "runsSearchedInFull", "runsFailed", "runs",
  "failureMessage"}`. Every path must be an estimate (`NotAReportZip` otherwise), and the
  `Query` of every row of every run must be equal or the command fails; a run without one is
  a warning. Warnings are written only once every run has been read and checked.
  Two searches can share a query and differ in their sources (Observed, #133), so the
  runs' Summary files, which give `Search Name` and `Case Name` (Observed), are compared
  too: runs whose `Search Name` differs, or whose `Case Name` differs, are refused (each
  name against the first run that gives it; the error says which kind of name differed
  and repeats neither), and a run that gives no `Search Name` is a warning when there are
  several runs. A search or case renamed between two runs is refused the same way, if its
  Summary then gives the new name (Assumption: no pair of estimates read spans a rename), and
  no other row of the Summary identifies the search: `Job ID` is the id of the operation
  that made the report (Observed, `docs/api-notes.md`, #140). `--allow-renamed` reads runs
  whose names differ, with one warning for each kind of name that differed, giving the number of
  different names and every run whose name is not the first one given, by position;
  `sameSearchVerified` is then false, and the last line of the table view says that the
  runs were not shown to be estimates of one search, as it does whenever that key would
  be false. A blank name counts as no name. Runs of different queries are
  refused with or without it. A run
  whose set of locations (those its Locations file lists and those it records a failure
  for, compared ignoring case and subtype) is not the first run's is a warning that counts
  the locations added and lacking and names none: the search's sources changed, or the
  runs are of two searches that share a name. Under `--json` the envelope also has
  `allSearchedInFull`, `locationsListed` (the distinct locations and subtypes that any
  run's Locations file lists or that any run records a failure for; a location that no
  Locations file lists and no failure names is not known to the command) and
  `sameSearchVerified` (true for one run alone, or when every run gave a query, a
  search name and a case name and none differed, so that the checks above covered every
  run). `allSearchedInFull` is true
  when at least one location is listed and every location listed, and every `--mailbox`,
  is `searchedInFull`; an empty `results` with `allSearchedInFull: true` is the positive
  statement that no location failed and each was searched in full, and it is a statement
  about one search only with `sameSearchVerified: true`. A failure that names no subtype
  keeps its own entry, with a null `subType`. In the estimates read from field use every
  Locations row and every Statistics error had a subtype (Observed, `docs/api-notes.md`),
  so a rerun has no row that is this entry's, and the entry is judged from the rerun's
  rows by subtype (#138). It is `searchedInFull` when a run whose collection check could
  be made records no failure for the location, lists it by subtype only, has every row
  (subtype and `LocationId`, ignoring case) that any of the runs lists for the location
  and a row of every subtype that a failure of any run names for it, and each of its rows
  for the location has the status `Succeeded`. A run cannot say which rows a location
  has, so the rows the runs name stand for them (Assumption), an unchecked run's among
  them. Three consequences follow. A run that lists fewer of them shows nothing for the
  entry. A further run that names one more row or subtype takes away what an earlier run
  showed, so here alone a run's credit depends on the other runs. And when no run that
  records the failure lists a row with a subtype for the location, or one of them lists a
  row for it with none, nothing says what failed: the entry stays `failed` whatever a
  rerun lists. A row for the location with no subtype of its
  own, with the status `Succeeded` in a checked run that records no failure for the
  location, shows the entry searched in full as it did before, and only an entry that a
  run failed is judged this way: one with no subtype that no run failed is left to its
  own rows. A subtype or row that no run names is not known to the command. Every other
  entry is still joined by location and subtype alone, so two rows of one subtype with
  different `LocationId` values are one entry there. `--results-only` prints the list alone, without these
  keys. Without `--json` the last stderr line says the same in words. Errors and warnings
  name a run by its position, never its path. Exit 0
  whatever is found. A `<case> <search>` form, and naming in `estimate`'s result the
  locations that also failed before, are not built.
- `parse summary <zip>`
- `parse items <zip> [filters] [--include-copilot] [--jsonl | --json [--force-buffer]]
  [--all-rows] [--max-unique N]`. The default is `--jsonl`: one line per unique item, written after the
  pass. `--all-rows` streams one line per row instead. `--json` buffers one document and is
  refused above 10,000 records unless `--force-buffer` is given. Each unique-item record has
  `key`, `keyKind`, `class`, `date`, `sender`, `senderDomain`, `recipientCount`, `title`,
  `conversationType`, `workload`, `copies`, `locations`, `hasAttachment`, `immutableId` and
  `internetMessageId`.

  Settled in PR 3.1:
  - `locations` is the number of distinct `Location ID` values among the item's copies; the
    ids themselves are not written. An `--all-rows` record has `locationId` in place of
    `copies` and `locations`.
  - `date` is RFC 3339 in UTC, with any fraction of a second kept, or `null` when `Date` is empty or cannot be read; `title` is
    `Subject/Title`, else `Conversation name`; `senderDomain` is the part after `@` of the
    address (the text inside `<…>` of `Name <addr>`), lowercased, and `null` for a Teams
    thread id (`19:…`).
  - Unique items are written by `date`, items without one last, then by `key`; `--all-rows`
    keeps file order, the `Items_N` files by `N` as a number.
  - `--sender` may be repeated (a row must match one), as may `--exclude-sender`; both, and
    `--class` and `--workload`, ignore case. A sender flag is read as a row's sender is, so
    `Name <addr>` as the output shows it matches `addr`. A date filter leaves out rows with no readable
    `Date`.
  - `--sender-domain` (added after v0.5.2) may be repeated (a row must match one) and keeps
    rows whose `senderDomain` is one of the domains, ignoring case; a row with no
    `senderDomain` (a Teams thread id or a list of addresses) never matches. A value that
    is not a domain of two or more labels, such as an address, is refused before the zip is
    read, without repeating it. `identity.domain_aliases` is not applied: `parse items`
    and `export read` do not read `config.json`'s `identity`, and `parse profile` applies it
    only to its counts, so one filter means the same in all three. Give each domain.
  - `--jsonl` names the default; with `--json` or `PURVIEW_JSON` it is refused, so that a
    failure is printed in the shape the output mode gives it. `--plain` (or `PURVIEW_PLAIN`)
    is refused, because there are no rows to print as tab-separated values; the same holds
    for `export index` and `export read`. `--force-buffer` without
    `--json` is refused. Without `--force-buffer`, `--json` stops the pass at the 10,001st
    unique item. `--max-unique` does not apply to `--all-rows`.
  - `--subject-regex` is compiled as given, spaces included, with a 1 MiB size limit, and
    matched against `Subject/Title` and `Conversation name` trimmed; an empty field is
    absent, so it matches no pattern.
  - Items are aggregated by key kind and key, so that an Internet message ID and an
    Immutable ID with the same text stay two items.
  - An items file's name is `Items_N_*.csv` or `Items_N-*.csv` (an add to a review set's
    report, Observed, PR 10.2), with ASCII digits for `N` and `.csv` in any ASCII case;
    `Kind` and the reader share that rule, and a zip is an estimate only with a
    `Statistics-*.csv`. Two items files of one `N` (leading zeros ignored), in either form
    or both, are refused with `NotAReportZip` and fixed text that names no file, since
    nothing says which file's rows come first.
  - The stderr summary has counts and column names only: rows, files, rows matched, unique
    items, those keyed by hash, rows with an unreadable `Date`, and missing columns.
  - `--wrap-untrusted` wraps `title`, `key` and `senderDomain` too (with `sender`, `class`
    and `internetMessageId`, already wrapped).
- `parse profile <zip> [filters] [--include-copilot] [--top N] [--bucket day|week|month]
  [--merge-local-part] [--max-unique N]`

  Settled in PR 3.2:
  - It prints one document, as the other `parse` commands do, and is not a JSONL command
    (section 3.3): `--json` gives `{"results": <profile>, "count": 1}`, and the table has
    `SECTION`, `NAME` and `COUNT`, with names cut at 80 characters.
  - Every count is of unique items, keyed and filtered as for `parse items`, with its
    `--max-unique` and its stderr summary.
  - The profile has `items`, `hashKeyed`, `copies` (`rows`, `mean`, `max`), `classes` and
    `workloads` (every value, `null` for an empty field), `senders` (`distinct`,
    `teamsThread`, `addressLists`, `none`, and `top`: `sender`, `items`, `addresses`),
    `senderDomains` (`distinct`, `top`), `teamsConversations` (`items`, `distinct`,
    `unnamed`, and `top` by `conversationName`), `histogram` (`bucket`, `undated`, and
    `buckets` of `start` and `items`, by start date) and `options`. The other lists are by
    count, most first, then by name.
  - `--top` cuts the sender, domain and conversation lists. It defaults to `defaults.top`,
    else 20, and zero is refused; `defaults.top` is read only when `--top` is absent.
  - `--bucket` defaults to `month`. A week is an ISO 8601 week from Monday, in UTC. A bucket
    is named by its first day, `YYYY-MM-DD`, and only buckets with items are listed.
  - A sender is read as `parse items` reads it: lowercased, `Name <addr>` as `addr`. A Teams
    thread id and a list of addresses separated by `;` (Teams file items; Observed) are
    counted apart, never as a person or a domain, and `parse items` gives a list
    `senderDomain: null` too. A sender with no `@` is counted by its text, with no domain.
  - A Teams item is one whose `Item class` starts with `IPM.SkypeTeams.`, in any ASCII
    case, because `Workload` is `Exchange` for Teams messages too (Observed). Teams items
    are counted by `Conversation name`; those without one are `unnamed`.
  - `identity.domain_aliases` maps the domain after `@` first, in one step: a target that is
    itself mapped elsewhere is refused. `identity.internal_domains` are mapped through the
    aliases too. `--merge-local-part` then counts every address in an internal domain by its
    local part alone, and is refused when no internal domain is set. A merged sender is
    shown as the address, after aliasing, that most of its items came under (the first by
    name on a tie), with `addresses`, the number of distinct addresses merged. Domains are
    never merged.
  - `--wrap-untrusted` wraps `conversationName` too, with `sender`, `senderDomain` and
    `class`.

Filters: `--since`, `--until` (on `Date`, both inclusive, UTC), `--subject-regex RE` (on
`Subject/Title` or `Conversation name`; a Teams message's `Subject/Title` holds the start of
its text), `--class PREFIX`, `--sender ADDR`, `--exclude-sender ADDR`,
`--sender-domain DOMAIN`, `--workload W`.

Copilot conversations (an `Item class` that is `IPM.SkypeTeams.Message.Copilot` or starts
`IPM.SkypeTeams.Message.Copilot.`, ignoring case; `report::items::is_copilot_class`) are a
person's prompts to Microsoft 365 Copilot and its answers, which a Teams search finds
(Observed, 29 November 2026; `docs/api-notes.md`). `parse items`, `parse profile`, `export
index` and `export read` leave them out by default, before the filters, and count them on
stderr (`parse profile` also as `copilotRowsLeftOut`); `--include-copilot` keeps them. The
exit code is unchanged. `--class` matches by prefix, so `--class IPM.SkypeTeams.Message`
alone would match them. `export index` does not list an entry whose row is one, because
its title can hold the prompt, but the entry still joins. `export read` skips one known by
its row before reading it, and drops one known only from the `.msg` before writing; an
error on a dropped item still counts towards exit 4. Whether a `.msg`'s own class always
matches its report row's is not known (only report classes were observed), so the report
row is the reliable test. The
report read for a join keeps every row. Every action plan (`search create`, `estimate`,
`report`, `export create`) whose query can match Teams messages (`kql::parser::
excludes_teams` is false) warns that the search finds them and that an export downloads
them. A query that restricts by item class (`--exclude-copilot`, `--only-copilot`,
`commands::action::CopilotAsk`, from `kql::parser::leaves_out_copilot`, `only_copilot` and
`has_item_class`) gets a warning of its own instead, and `search create` an effect line: what
the query asks for, and that the restriction is documented and not yet observed to take effect
(issue #34). The warning for an exclusion says how to check and to treat an export as
downloading them meanwhile; the one for Copilot conversations only says that an export
downloads them; a query that asks for them and leaves them out is said to match nothing.

#### `purview export index <items.zip>... [--report <Reports-…zip | Items_N_*.csv>]` (local; phase 4)

Joins items zips to the report CSV through `Target path` (section 4.8), without parsing any
message but those of Teams transcripts (section 4.13). One JSONL record per entry: entry name, part, compressed and uncompressed size,
`joined`, and the CSV fields of section 7.6.
- Without `--report` it lists entries only. Records carry `joined: null`, and the command
  exits 0 when no entry is `notUnderstood`.
- With `--report`, it exits 4 too if any item was not exported, any entry or row stays
  unjoined, or a part is missing.

Output is JSONL by default; `--json [--force-buffer]` as for `parse items`.

Settled in PR 4.2:
- A record is `{"entry", "part", "kind", "compressedSize", "size", "joined"}`, `kind`
  `message`, `transcript`, `document`, `notUnderstood` or `notExported` (PRs 9.9, 9.10 and 9.12), the sizes as the
  zip's central directory declares them, then the row's fields: `key`, `keyKind`, `class`,
  `date`, `sender`, `senderDomain`, `recipientCount`, `title`, `conversationType`,
  `workload`, `hasAttachment`, `immutableId`, `internetMessageId` (as `parse items` gives
  them), `locationId` and `exportStatus` (the row's `Status`). Without a row they are
  `null`, so every record has the same keys. No entry but an HTML file is decompressed;
  the sizes are kept when the zip is opened.
- An item entry is a `.msg`, in any case, outside `SharePoint/`: `Exchange/Items/` and 32
  hexadecimal digits, or, with friendly names, its folder path and a name made from its
  subject (both Observed). Any other entry is listed with `kind` `notUnderstood` and makes the
  run exit 4 with `ContentNotUnderstood` (PR 9.10; before, it was skipped and counted). An
  empty entry whose name ends in `/` is a folder: counted, not listed. A zip given as an items zip that
  holds `Items_N_*.csv` or `Items_N-*.csv`, `Locations-`, `Statistics-`, `Summary-` or `Settings-*.csv` (in any ASCII case; `N` is
  digits), or a
  `.zip`, is refused: it is a report, an estimate or a whole export package.
- Neither `export index` nor `export read` reads PST, and each refuses a PST export's
  inputs with `PstPart` before any record is written. A PST export's mail is in a part named
  `PSTs.001.<export name>.zip`, holding `Exchange/<mailbox>.001.pst` files; the same
  export's `Items.1.001.<export name>.zip` part held only a Teams transcript,
  `Exchange/<mailbox>/TeamsMessagesData/item.html`; and the report's `Target path` puts
  each mail item inside a `.pst` in the `PSTs.` part (Observed, one export). So a zip is
  refused when it has no `.msg` entry and an entry whose name ends in `.pst` (any ASCII
  case; only the names are read), or when it has no `.msg` entry and the `manifest.json`
  beside it lists a `PSTs.*.zip` file of the same case and operation; and a report is
  refused when a row's `Target path` is in a `PSTs.*.zip` part. A zip with a `.msg` entry
  is never refused for its manifest. An items part given alone, with no manifest beside it and no report,
  cannot be told from an export's part that holds no items, and is listed as before.
- A part's name is the `serverFileName` that the `manifest.json` beside the zip gives its
  file, under the name given or another name for the same file (as `download` finds it),
  when the entry's `size` is the file's; else the file's own name, with a warning when the
  manifest cannot be read or the size differs (as after a replacement whose rename failed).
  A zip given through a link is read as the file it reaches, with the manifest beside that
  file. Each zip is opened once: its size, identity and listing all come from that open
  file, which is closed before the next is opened. One file given twice, or two zips with one part name, are refused. On Windows files
  are compared by canonical path, so two hard links to one file are two files there.
- `--report` ending in `.zip`, in any ASCII case, is read as a report zip, its
  `Items_N_*.csv` files in order of `N`, under the report limits; anything else as one
  items CSV file. Rows are neither filtered nor deduplicated. A report without a `Target
  path` column is `NotAReportZip`; other missing columns are named in a warning, and the
  fields they give are `null`, apart from `title`, which falls back to `Conversation name`
  as in `parse items`.
- Part and entry are compared exactly. A row whose `Target path` repeats an earlier row's,
  or is missing or has no `\`, joins nothing and counts as unjoined.
- Every zip is opened, and the report read whole, before any record or warning is
  written, so that a failure leaves stdout and stderr to its error alone; `--json` past
  10,000 entries without `--force-buffer` is refused then too.
- Exit 4 reasons are `ContentNotUnderstood`, `ItemsNotExported`, `EntriesUnjoined`,
  `RowsUnjoined`, `PartMissing` and `RedactionFailed`, with counts only, never a name. They go to stderr as `incomplete:
  <code>: <message>`, after the summary; under `--json` the document also gains
  `outcome`, and is printed whole even under `--results-only`.
- `limits.export_zip_entries` caps an items zip's entries, directories included. `export
  read` keeps the built-in 1,000,000, as it reads no configuration. A zip over its entry
  limit is refused without repeating the limit, which may be configured.
- A row whose `Status` is present and not `Successful` is an item Purview did not export (Observed: `Skipped` and `Retrieval error`, with the reason in
  `Error detail`). After the entries it gets a record of its own, in the report's order:
  `kind` `notExported`, `entry`, `part`, `joined` and the sizes `null`, the row's fields,
  `exportStatus`, `exportError` and `document`; the run exits 4 with `ItemsNotExported`
  (PR 9.10). It never counts as unjoined too, and never joins: an entry with its path is not shown to be
  the whole item, and is unjoined. `--wrap-untrusted` wraps `exportStatus` and `exportError`. Without
  `--report` the summary says that nothing shows whether the export is complete.
- On the maintainer's private export (one part, 31 items), every entry joined, and an
  independent Python join agreed on the sizes and on every field of every record
  (Observed). That export's items zip held no directory entries.

Settled in PR 7.2 (documents):
- A document entry is any file below `SharePoint/` (`export::join::is_document_entry`):
  `SharePoint/Items/`, 32 hexadecimal digits, a dot and an extension (Observed, PR 7.0), or,
  with friendly names, the file's folder path and name (Observed). Before PR 9.9 the 32
  digits were asked for. A document with no extension, a dotted one
  (`.old.zip`) or a long one is still a document, listed and joined, so that its report
  row never stays unjoined (Assumption: not observed either way). Neither the report-file
  test nor the PST test judges such an entry. Only `export document`'s file name keeps
  the narrow rule (`join::document_file_name`: a dot and 1 to 16 ASCII letters and digits
  that are not one of the kinds a folder view acts on merely by showing them, else no
  extension). Its stem is the entry's digits, or `document-` and the first 32 hexadecimal
  digits of the entry's SHA-256 when it has a friendly name. A document's row is joined as a mail item's is, its `Target path`
  assumed to be `<part>\SharePoint\Items\<id>.<extension>` (Assumption, by analogy
  with mail; PR 7.0 did not record it).
- A document's record has every field above, and `document`: `fileName`,
  `fileExtension`, `originalPath`, `documentLink`, `authors`, `created`, `modified` and
  `nativeSha256`, from the row's `File name`, `File extension`, `Original path`, `SPO
  document link`, `Doc authors`, `Doc date created` (else `Created`), `Last modified
  time` and `Native SHA 256` (the names Observed in the header of an export's item report
  in field use of v0.7.1, whose rows held no document; PR 7.0's report of documents filled
  these fields, Observed). The header has both `Created` and `Doc date created`, and which
  a document's row fills is not known: `created` takes `Doc date created` when it is not
  empty, else `Created` (Assumption). Each is `null` without a row, or when the column is
  missing or empty; the two times are `null` when they do not read as `Date` does, and
  the hash when it is not 64 hexadecimal digits, which is lower-cased. A mail item's
  record has no `document`, so it is as before. The document columns are never named as
  missing. `--wrap-untrusted` wraps `fileName`, `fileExtension`, `originalPath`,
  `documentLink` and `authors`; the link, a URL, keeps only its scheme, host and path, as
  every URL printed. The summary adds `(N documents)` after the count listed when there
  are any.
- A zip whose entries include report files or a `.zip` is still refused, but a document's
  own entry is not judged: a user's `.zip` in OneDrive made PR 7.0's part look like a
  report package (Observed; a document's `.csv` name could not have matched the report
  names, Derived from the code). Likewise a document whose name ends in `.pst` does not
  make a zip without `.msg` entries a part of a PST export; a manifest that lists a
  `PSTs.*.zip` part still does. `export read` shares both checks.

#### `purview export read <items.zip>... [--report <…>]` (local; phase 5)

Reads headers and body text from each `.msg` and writes one JSONL record per item to stdout
(section 4.11). Flags:

| Flag | Meaning |
|---|---|
| `--body text\|html\|none` | default `text` |
| `--max-body-chars N` | default 200,000; longer bodies are cut and `bodyTruncated` set |
| `--cut-quoted` | cut at the first quoted-reply marker |
| `--thread-dedup` | drop an item with the same Internet message ID as an earlier kept item, or, for an item without one, the same conversation (the report's, else the normalised subject), date (the report's, else the sent time) and sender; an item with no Internet message ID and missing any of the three is kept. An item with an error, its own or that of a message attached to it, or one that did not join a row of `--report`, is always kept, and an item with an error is not remembered, so a later readable copy is kept too; applied after reordering. Each kept record without an error has `copies`, and the items are read twice to count them |
| `--headers` | include transport headers when present |
| `--max-entry-bytes SIZE` | default 64 MiB per `.msg` |
| `--jobs N` | parse threads, 1 to 16, default 4 |
| `--report <Reports-…zip \| Items_N_*.csv>` | join each item to its report row, as `export index` does |
| `--entry NAME`, `--immutable-id ID` (repeatable) | read only these items; an entry is matched exactly, as given |
| `--jsonl` (default), `--json [--force-buffer]` | as for `parse items`: `--json` is refused above 10,000 items unless `--force-buffer` |
| filters | as for `parse items` |
| `--include-copilot` | read Copilot conversations too; left out and counted by default (see `parse items`) |
| `--match TERM` (repeatable) | mark each record's `localMatch`: whether the item's own text holds this word, phrase or prefix (`word*`) |
| `--match-query KQL` | mark it by the words and phrases of this query outside `NOT`, such as the search's `contentQuery` |
| `--match-weak TERM` (repeatable) | with `--match` or `--match-query`, a weaker form such as a forename: a record its text holds only this form of counts as `weakOnly`, never `addressOnly` (section 4.11, "Counting by field") |
| `--near TERM` (repeatable), `--within N` | together, with `--match` or `--match-query`: set each record's `nearMatched`, whether its body holds a term with at most `N` words, 1 to 50, between it and one of these words, phrases or prefixes (section 4.11, "Measuring proximity") |

At the end it writes a summary to stderr: items read and failed, each broken down by item
class, and, with `--report`, the items joined and unjoined. Exit 4 if any item has an
error (its record, when written, has `error` set), an item read has no report row (its
record, when written, has `joined: false`), or either happens to a Copilot conversation
left out by default, which is counted but not written, or an `--entry` or `--immutable-id` matched nothing.
The command refuses to run when stdout is a terminal, always: bodies are colleagues'
and outsiders' mail. Section 9 explains where the output should go.

Settled in the first `.msg` reader PR (PR 5.1 with the body selection of PR 5.2):
- The smallest form: `export read <items.zip>...` with `--max-entry-bytes`,
  `--max-body-chars` and `--json`, local, with no sign-in and no configuration read. There
  is no `--to-terminal`: a terminal stdout is always refused. The CSV join (`--report`,
  `joined`, and `class`, `date`, `workload` and `conversationName` from the report), the
  admission window and reorder buffer, `--jobs`, `--cut-quoted`, `--thread-dedup`,
  `--body`, `--headers`, the filters and `--force-buffer` wait for later PRs; `--json` is
  refused above 10,000 items.
- A record has `entry`, `part`, `class`, `subject`, `conversationTopic`,
  `internetMessageId`, `from`, `sender`, `to`, `cc`, `bcc` (each `{"name", "address"}`),
  `sent`, `received`, `attachments` (`{"name", "size"}`), `body`, `bodySource`,
  `bodyTruncated`, `error` and `errorDetail`; `class` is the `.msg`'s own. A record for an
  item that could not be parsed (`entryTooLarge`, `entryUnreadable`, `cfbInvalid`) or
  printed (`redactionFailed`) has only `entry`, `part`, `error` and `errorDetail` (from PR
  5.2b, one that could not be parsed also has `joined` and the row's fields). An
  entry that is not a `.msg` was skipped and counted; PR 9.10 lists it. An entry over `--max-entry-bytes` is
  `entryTooLarge`; one the zip cannot give is `entryUnreadable`.
- `PidTagAttachSize` is absent from exported attachments (Observed), so an attachment's
  size is the length of its data stream, `__substg1.0_37010102`, read from the container's
  directory.
- `from` and `sender` are Graph's pair: `from` is the mailbox the message is from as its
  recipients see it (`PidTagSentRepresenting*`), `sender` the mailbox that sent it
  (`PidTagSender*`); they differ when a delegate sent on another's behalf (Docs:
  MS-OXOMSG). An item with no sent-representing properties is from its sender. On the
  private export the two were the same on every item (Observed).
- A sender with no SMTP address keeps its Exchange address (Observed: two of 31 items). A
  recipient type has the `MAPI_SUBMITTED` flag of a resend masked off; a missing type is To.
- Before conversion: `<head>`, `<style>` and `<script>` are removed with their content,
  VML and Office rules only when they set `behavior`, and `<hr>` is kept as `---`. Office's
  conditional comments need nothing: a hidden one is one HTML comment, which the parser
  drops, and a downlevel-revealed one's markers are comments around text that is kept.
  A link is its text alone: `html2text`'s rich decorator writes nothing around a link,
  where the plain one writes `[text]` and the bracket runs on to a URL, hiding its host
  from the redaction. The link's target is never shown. Conversion uses `html2text`'s raw mode, which gives each table cell its own line
  and draws no borders, so a table is never wider or longer than its text; a huge span
  stays cheap, and spans whose sum overflows panic inside `html2text`, which gives
  `bodyDecode` (Derived from its source). The
  width is 10,000 or more than the HTML's length, whichever is larger, so that no word is
  broken across lines: the URL redaction that runs on the text afterwards then sees every
  URL whole (Derived from `html2text` 0.17's source and tests). A converter that fails or
  panics gives `bodyDecode` unless there is a plain-text body. Struck-through text is
  converted without combining strokes, which would hide a URL from the redaction. Every URL
  in a body, from HTML or text, keeps only scheme, host and path, as in other free text,
  before `--max-body-chars` cuts the body, so that a query neither survives as an OData
  option of a body that is one URL alone nor takes the place of text under the cap. A URL
  that the cap falls inside is dropped, so that a URL cut short is not read as a new one. A
  query already redacted (`?REDACTED`) is left as it is when the record is redacted again.
- The container is refused as `cfbInvalid`, with a fixed `errorDetail`, when its header's
  FAT, DIFAT or mini FAT sector counts do not fit in the item, before `cfb` reads it; so is
  an item with a property stream that exists and cannot be read in full, and one whose
  streams read add up to more than twice its size (streams sharing sectors).
- An entry is `entryTooLarge`, without being read, when the size its zip declares passes
  `--max-entry-bytes`, and also when reading it passes the limit; one refused for its
  compression ratio, or unreadable for any other reason, is `entryUnreadable`.
- The stderr summary counts items by class under fixed labels (the classes seen in exports,
  else `other`), so no text from an item reaches stderr; `class` is wrapped by
  `--wrap-untrusted`.
- JSON Lines are prepared as every JSON document is: URLs redacted, `--wrap-untrusted` with
  one marker for the run and the notice on stderr, secrets redacted as values.
- `cfb` 0.16.0 (released 2026-10-31) and `html2text` 0.17.4 (released 2026-10-18).
- The cross-check is `tests/scripts/msg-crosscheck.py`, run by hand. On the maintainer's
  one private export of 31 items it agreed with `extract-msg` 0.55.0 on subject, sent time,
  body and To for every item and on CC for the 18 with CC recipients (Observed). Of the 29
  items with an SMTP sender, 25 agreed on the whole address; on 4, `from`
  (`PidTagSentRepresentingSmtpAddress`, the same as `PidTagSenderSmtpAddress` there) had
  the same local part in another domain than the address `extract-msg` gives from the
  From header, which shows it only as the display name (Observed): `from` is the
  mailbox's own SMTP address, not always the address the message was sent as. Senders are
  compared whole and that case is counted apart; recipients are compared as sets of
  address local parts. A field empty in one reader never agrees with a
  filled one, and a field empty in both is counted apart.
  From PR 5.3 the `msg-crosscheck` CI job also runs it on generated items (below).

Settled in PR 5.2a (the pipeline of section 4.11):
- `--jobs` takes 1 to 16, default 4; any other value is refused with a fixed message that
  does not repeat it. A thread the system will not start is the command's error. The window is `2 × jobs` items, each up to
  `--max-entry-bytes`, so the largest window is 32 items. Records are unchanged, and the
  output, stdout and stderr, is byte for byte the same for every `--jobs`: on the
  maintainer's private export it was the same as before the pipeline for 1, 4 and 16
  (Observed).
- A permit is taken for each `.msg` entry, before it is read, including one refused before
  parsing (`entryTooLarge`, `entryUnreadable`), for each entry listed and not read, and for
  each `notExported` record; an empty folder takes none.
- A panic while an item is parsed gives that item `cfbInvalid` with a fixed `errorDetail`,
  and the run goes on. The panic prints nothing: `main` sets a panic hook (`src/panics.rs`)
  that is silent for a panic caught by `panics::caught`, as this one and one in `html2text`
  are, and that prints one fixed line with the source file's name and line, never the
  panic's message, for any other.
- An items zip that cannot be opened ends the run with exit 1 after the records of the zips
  before it, as before (changed in PR 5.2b: now before any record). Once the output stops,
  for any reason, the reader opens no further zip and walks no further entry.
- The memory test reads 20,000 items of about 300 KB in three zips, written to a null
  stdout, at a peak resident memory of about 30 MB on macOS (Observed, synthetic data).

Settled in PR 5.2b (the join, the selection and the thread options):
- Every items zip is opened, named and checked, and the report read whole, before anything
  is written, as in `export index`: a zip that cannot be opened, that holds report files, or
  that is a part of a PST export (`PstPart`), writes no record: its error goes to stderr,
  or as the one document on stdout under `--json`. Parts are named as `export index` names them,
  from the `manifest.json` beside the file; one file given twice, or two with one part name,
  are refused. Each zip's file stays open for the run.
- `--report` is optional. The report is read under the built-in report limits, as the
  command reads no configuration. Each record gains `joined` (`null` without `--report`) and
  the row's `date`, `workload`, `conversationName`, `immutableId`, `locationId` and
  `exportStatus`, `null` without a row; a record with an error has them too. `class` stays
  the `.msg`'s own, so that records do not change when a report is added (Abe's decision,
  28 November 2026); on the private export the `.msg` and the report gave the same class on
  all 31 items, every one `IPM.Note`, so Teams items are unchecked (Observed). On the
  maintainer's private export every item joined, and `joined` and the five fields that
  `export index` also writes agreed with it on every record (Observed); `conversationName`
  was empty on every row there.
- Opening every zip and reading the report before anything is written changes what PR 5.2a
  settled (Abe's decision, 28 November 2026). It keeps one open file per part for the run,
  where `export index` holds one at a time; exports of more than one part have not been
  observed.
- Exit 4 also when an item read has no row, or an `--entry` or `--immutable-id` matched no
  item. The reasons are `ItemsFailed`, `ItemsUnjoined` and `SelectionUnmatched`, with counts
  only, on stderr as `incomplete: <code>: <message>` after the summary; under `--json` the
  document also gains `outcome`, and is printed whole even under `--results-only`, as for
  `export index`. Report rows with no item in the parts given, rows for parts not given,
  and rows whose `Target path` repeats an earlier one's or cannot be read were counted in the
  summary alone; since PR 9.10 they are exit-4 reasons.
- The filters of `parse items` and `--immutable-id` need `--report`; they apply to the row
  before the item is read. An item with no row is still read, so that it is reported as
  unjoined. `--entry` names an entry as the zip writes it; `--entry` and `--immutable-id`
  together select the items either names. Values are trimmed and never repeated.
- `--body html` gives `PidTagHtml` decoded with its code page and not converted, else the
  text body as for `text`, also when the HTML body holds only white space; `--body none`
  gives no body and reports no body error (`--match` and `--dedup` still read them). Every URL in either loses its query, as in other
  free text. In HTML a URL ends only where the markup surely ends it, so that no part of a
  query is left: at white space; inside a tag, read from its `<` with quotes followed, at
  the quote that opened its attribute value, or, unquoted, at `>`; between tags at `<`.
  Other quotes stay part of the URL. A CSS `url(…)`, in a `<style>` element or a `style`
  attribute, therefore loses what follows its URL up to that point. Known gaps, left open
  by Abe's decision of 28 November 2026, where part of a query can stay in an HTML body: a
  non-breaking space inside a URL (it ends the URL as white space does); a `?` written as a
  character reference such as `&quest;`; and quotes inside an HTML comment, which the tag
  reading takes for attribute quotes. Use `--body text` when the output is to be shared;
  rewriting URLs through a parsed document would close these. A space is written
  after it, so that the redaction of the output, which ends a URL only at white space, keeps
  the markup and text after it.
- `--headers` adds `PidTagTransportMessageHeaders` as `headers`, `null` otherwise or when
  the item has none; `--wrap-untrusted` wraps it. Each full record also has `quotedCut`.
- `--cut-quoted` cuts a text body at the first line that is `From: ` and more, `-----Original
  Message-----` (any spaces inside the dashes), `On … wrote:`, or 32 underscores, each
  alone on its line apart from spaces or tabs after it, and removes the white space before
  it; it is refused with `--body html` or `none`. On the private
  export, 23 of 31 bodies held a marker, none on the first line (Observed).
- `--thread-dedup` runs after reordering. A record with an Internet message ID repeats only
  a record kept with the same ID (Abe's decision, 28 November 2026: two receipts with one
  subject, sender and second are two messages), whatever the order; a record without one
  repeats any record kept with its key. The key is the
  record's `conversationName`, else its subject with any `RE:`, `FW:` and `FWD:` prefixes
  removed, white space collapsed and lowercased; its `date`, else `sent`; and its `from`
  address, else `sender`, lowercased, all three required. A record with an error, its own or that of a message attached to it, one with
  `joined: false`, one with `attachmentsMissing` true, and one without an ID or a whole key, are
  never dropped: the first three are what exit 4 is about. An unjoined record's ID and key still count as seen; a record
  with an error's do not, so that a later readable copy is kept. Dropped records are counted in the
  summary as repeats. A kept record has `copies` (issue #56): itself, plus each record
  dropped as a repeat of the ID or of the key that it was the first kept record to carry,
  so that the counts of a run add up to its records without an error. An unjoined copy
  kept after the first stands for itself; a record with an error has no `copies`. A kept
  record is written before its later copies are read, so the items are read twice (Abe's
  decision, 2 December 2026): a first pass with the same options, the same open files and
  its own copy of the report's rows counts the repeats by the digest of the ID or key and
  writes nothing, then the second pass writes. Memory is the window, the digests and, in
  the first pass, a second copy of the rows; the run takes about twice as long. A zip that
  cannot be read in the first pass ends the run before anything is written, since counts
  from a part of the items would be wrong, and so does a `--json` document that the first
  pass finds past 10,000 records. The first pass takes a second handle on each part only
  when it reaches it. Without `--thread-dedup` or `--dedup` there is one pass
  and no `copies`, stdout is unchanged, and the summary says how many records the flag
  would drop and names it. On the private export it kept 10 of 31 items, one for each distinct
  Internet message ID (Observed); with `--body html` every body there kept its markup to the
  closing `</html>` (Observed).
- `--json` past 10,000 items is refused before anything is read when no selection, filter
  `--thread-dedup` or `--dedup` is given; with one, when the document would pass 10,000.
  `--force-buffer` lifts it. Under `--json` the warnings (the report's missing columns, a
  manifest that cannot be used) wait until the document is ready, so that a failure leaves
  stderr empty.
- `--verbose-fields` is not added: `class` is the only field that both the `.msg` and the
  row give, and the record keeps the `.msg`'s.

Settled in PR 5.3 (the CI cross-check):
- The items are generated when the job runs, never committed: `tests/generated.rs`, an
  ignored test, writes `Items.1.001.zip` of `msggen` items to `$PURVIEW_FIXTURES_DIR`,
  with the export's report and an estimate zip for the release smoke test (section 10).
  Entries are named with 32 hexadecimal digits, as exports name them; the job names items
  12 (Teams) by entry.
  The job runs it with `--ignored`, then `purview export read` on the zip, which must exit
  4 exactly (one item has an error, `unsupportedClass`), then the script. The items
  cover an HTML body with CC recipients, a text body, both bodies with different words, a
  cp1252 HTML body, a Windows-1251 HTML body with no charset declaration, VML style
  rules in a `<style>` element and a conditional comment (the VML text left in visible
  body text is covered by `tests/msgs.rs` alone, because checking it would copy the Rust
  rule into the script), an HTML body with no text beside a text body, an HTML
  reply of one emoji, a message sent on
  behalf of another mailbox, a message whose strings are all 8-bit, an RTF-only body
  made from HTML, and a Teams system message.
- `extract-msg` 0.55.0 read `msggen` items as it reads exported ones, with three
  differences found in the generator's first items (Observed, 29 November 2026):
  - A message sent on behalf of another mailbox with no transport headers: `extract-msg`
    gives the delegate (`PidTagSender*`) as its sender, where `from` is the mailbox shown
    (`PidTagSentRepresenting*`). It reads the From header when there is one, so the item
    carries transport headers, as the exported items do.
  - An 8-bit subject in a message whose other strings are Unicode: `extract-msg` gives no
    subject. The item's strings are therefore all 8-bit; the mixed case stays covered by
    `tests/msgs.rs` alone.
  - An RTF-only body (`PidTagRtfCompressed`): `extract-msg` takes a body from RTF that
    encapsulates HTML (`\fromhtml1`), as `export read` does, and the fixture holds such an
    item. From other RTF it takes none, where `export read` gives the text, so that is
    covered by the tests of `src/msg/rtf.rs` alone.
- The script reads each field on its own, so a field `extract-msg` cannot read is counted
  and the other fields are still compared. The body it compares is the HTML body's text
  unless it is only white space, else the text body, as `export read` chooses. A binary HTML body is
  decoded by the script with Python's codec for `PidTagInternetCodepage` (UTF-8 when it is
  missing), because `extract-msg` 0.55.0's prepared HTML guesses the encoding: a Windows-1251
  body without a charset declaration came out as Windows-1252 (Observed, 29 November 2026).
  An unknown code page leaves the body unread, which fails the run. It exits 1 when a field differs; an entry has no
  record or more than one, or a record names no entry; `extract-msg` cannot read an item
  or a field (apart from an item `export read` gives as `unsupportedClass`, the one
  exemption of section 8.7); or no field was compared. Error codes are printed only from
  the fixed list `export read` writes, others as `other`.
- Bodies are compared as lower-case words. On an export they need only be 80% alike,
  because `html2text` and the script's own tag stripping turn HTML into text differently:
  on the private export every body was alike and none equal (Observed). The job passes
  `--strict`, under which the generated bodies must be equal, every field must agree on
  at least one item, and no item may be counted apart for a reason only real exports
  explain (a sender with no SMTP address or in another domain, recipients without
  addresses). It also passes `--expect-error` for the one item with an error
  (`unsupportedClass`, the Teams one), so that any other item with an
  error fails it, and an entry it names that is not in the zip fails it too.
  On the maintainer's private export it gave the counts recorded for the first `.msg`
  reader PR and exited 0 (Observed).
- `extract-msg`'s own dependencies are held by `exclude-newer` in the script's metadata,
  not a lock file, because a lock file holds package index URLs that the public-data lint
  refuses. The job pins `uv` by version and `astral-sh/setup-uv` by SHA.

Settled in the hit-marking PR (backlog item F25, part B1). Abe decided on 29 November 2026
that no record is left out for its mark, that `--match` and `--match-query` are both given,
that any attachment makes a miss `unchecked`, and that `--body none` and `--body html` read
the text for matching; the rest was settled in review:
- `--match` and `--match-query` set `localMatch` and `matchedTerms` on every record
  (section 4.11, "Marking local matches"). Without either, both are `null`. The two may be
  given together; their terms are pooled. A record is never left out for its mark:
  `--hits-only` and `--context N` wait for a conversation key (part B2), because the field
  test's findings relied on context messages that held no term, and zip order is not
  conversation order.
- `--match-query` is read by the guard's parser, so a portal query outside its subset is
  refused and `--match` takes its terms instead. It runs no guard and checks no
  narrowing. The query is not the search: copy it from `search get <case> <search> --json
  --results-only` only after that command exits 0, check that `contentQuery` is a string
  that is not blank, and run that `search get` without `--wrap-untrusted` and with
  `PURVIEW_WRAP_UNTRUSTED=false`, because the parser refuses its markers.
- A value of `--match` is refused, by its place and never repeated, when it is blank,
  holds a control or invisible character or a web address, has a `*` other than one at
  its end after a letter or digit, or holds no letter or digit. A query is refused when
  it does not parse, with the parser's column and reason, or has no word, phrase or
  `subject:` value outside `NOT`. Each is refused before any zip is opened.
- Under `--body none` and `--body html` the text body is read for matching in the same
  parse, as `--body text` would give it, and thrown away; the record is the same as
  without matching apart from the two fields. A text that cannot be read makes the item
  `unchecked`; under `--body none` its `error` stays `null`, as before.
- The summary gains `marked by local match: N matched, N not matched, N unchecked (N with
  no text read, N with attachments not read, N where the query can match without a
  term)`, counting the records read after Copilot conversations are left out and before
  `--thread-dedup` drops repeats, and printed on every run with a match option, with
  zeroes when nothing was read. The exit code does not change.
- `matchedTerms` is in `UNTRUSTED_KEYS`: a query's terms are tenant text.
- On the maintainer's private export (31 mail items), 14 items have attachments, 11 of
  them only image file names (by extension), so each of those 14 is `unchecked` unless it
  matches (Observed, counts only). The rate on Teams items is not observed.

Settled in the field-match PR (#128). For a data subject access request, mail that names
the person only as a sender or recipient can often be answered with a count, while mail
whose text discusses them needs review; `localMatch` alone could not tell the two apart.
In field use, the split measured by a script over `export read` output showed
three things a built-in count must handle (Observed, in field use): the answer depends
heavily on `--cut-quoted`; many messages carry an attachment, and where nothing in the
text names the person such a message is unchecked, not address-only; and a search on
surname and address does not see text that names the person by forename alone.
- Each record of a matching run has `matchedFields` (section 4.11, "Counting by field"),
  `null` without a match option, `[]` on a record that could not be read, and
  `matchCategory`, the name of the category the record is counted under (`null` without
  a match option; `unchecked` on a record that could not be read). Both are set in the
  parse worker, or by the writer for a record that could not be read, so they are the
  same for every `--jobs`. `localMatch`
  and `matchedTerms` are unchanged: they still read the whole body.
- `--match-weak TERM` (repeatable) needs `--match` or `--match-query`, and is refused
  alone before any zip is opened. A value is checked and refused as a `--match` value
  is, naming `--match-weak`. A weak term that folds to the same words as a term is
  dropped. Weak terms never set `localMatch`, `matchedTerms`, `matchedFields` or the
  sender split; they are matched in the same fields, and the record's `weakFields` lists
  where: `null` without the option, and `[]` when every value given duplicated a term.
- The summary gains a `local match by field` line after the marks line, saying whether
  `--cut-quoted` was on and how many bodies it cut, and whether `addressOnly` is an upper
  or a lower bound (only for the terms given, the quote markers recognised and the text
  read), then one line per category with its count and how many of those had
  the sender matched. The counts are taken where the marks are: after Copilot
  conversations are left out and before `--thread-dedup` drops repeats, so they add up
  to the records the marks line counts. Under `--json` the envelope has `matchSummary`
  (`cutQuoted`, `bodiesCut`, `addressOnlyBound` and `categories`, each category with
  `senderMatched` and `senderNotMatched`), numbers and fixed words only. `--results-only`
  prints the records alone and leaves it out on exit 0; on exit 4 the whole envelope is
  printed, as for every `export read` run, so `matchSummary` is there beside `outcome`.
  The exit code does not change.
- The issue's optional `--summary-only` is not built.
- `matchedFields`, `weakFields` and `matchCategory` hold fixed names, not tenant text, so
  they are not in `UNTRUSTED_KEYS`; a record replaced for a secret keeps all three.

Settled in the proximity PR (#127, the local half). When it was built the query guard
refused `NEAR` and `ONEAR`, since nothing about them had been checked against the
service. The NEAR PR has since built `NEAR(n=N)` on searches with named sources
(section 6.3); `ONEAR` is still refused. In field use, a rule of "a topic within N words
of the name" counted over an approved export cut topic matches by about an order of magnitude against
"the topic anywhere in the body" (Observed, one mailbox). `--near` and `--within` measure
that cut locally, before anyone relies on it.
- `--near TERM` (repeatable) and `--within N` go together, and both need `--match` or
  `--match-query`; each is refused without its partners before any zip is opened. `N` is
  a whole number from 1 to 50, parsed by the tool, not Clap, so that the refusal does not
  repeat it. A `--near` value is checked and refused as a `--match` value is, naming
  `--near` and its position. A value that folds to the same words as a term, with or
  without a trailing `*`, is refused: since two occurrences may not share a word, it
  would measure how close two mentions of that term are, not how close the term is to
  another topic. A repeat is dropped.
- Each record of a run with `--near` has `nearMatched` (section 4.11, "Measuring
  proximity"): `true` or `false` on every record whose text body was read, `null` on a
  record with none (an error such as `rtfOnly`, an item that could not be parsed, or
  one with no text body), and `null` on every record without `--near`. It holds a
  boolean, not tenant text, so it is not in `UNTRUSTED_KEYS`, and a record replaced for
  a secret keeps it. `localMatch`, `matchedTerms`, `matchedFields` and `matchCategory`
  do not change.
- The summary gains a `near:` line after the counts by field: of the records with a term
  in the body, how many have a `--near` term within `N` words of one, numbers only.
  `matchSummary` gains `near`: `{"within", "bodyMatched", "nearMatched"}`, or `null`
  without `--near`. The counts are taken where the categories are, after Copilot
  conversations are left out and before `--thread-dedup` drops repeats. `bodyMatched`
  counts the records with `nearMatched` not `null` and a term in the body, so it equals
  the `bodyMatched` category's total unless a body match came from an item whose text
  was not read. The exit code does not change.
- `--near` is the tool's own measure, and nothing here says how Purview counts the words
  of its `NEAR(n=N)` (section 6.3).

Settled in PR 7.2 (documents; section 4.11, "Documents"):
- A document entry (`export index`, "Settled in PR 7.2") gets a record of its metadata
  alone; nothing of it is read, so it cannot have an entry error. The record has the
  fields every record has (`entry`, `part`, `joined`, the match fields and the row's
  `date`, `workload`, `conversationName`, `immutableId`, `locationId` and
  `exportStatus`), then `class` from the row (there is no `.msg` to give one), `size`
  as the zip's directory declares it, `document` as in `export index`, and `error` and
  `errorDetail`, both `null`. It has none of the message fields. A mail record is as
  before and never has `document`.
- The document test comes before the `.msg` test, so a user's own `.msg` file in OneDrive
  is a document, not mail. The selection, the filters on the row and the join apply to
  documents as to items, and a document with no row counts towards `ItemsUnjoined`.
- A document takes a permit and keeps its place in zip order, as an item refused before
  parsing does, and counts towards `--json`'s 10,000 records. `--thread-dedup` never drops
  one and gives it no `copies`; `--match` and `--match-query` mark it `unchecked`, as no
  text was read, and it is counted with the other unchecked records.
- The summary counts documents on a line of their own, `documents: N, each from the
  zip's directory and its report row, not read`, with the `export document` command, and
  not among the items read. A mail-only run's output is unchanged. Text extraction from
  Office files and PDFs is a later item.

Settled in PR 9.10 (accounting for everything; section 4.13):
- An entry that is neither a `.msg` nor a document, nor an empty folder, gets a record as a
  document does, with `kind` `notUnderstood`, and the run exits 4 with
  `ContentNotUnderstood`, which is its one reason even when it has no row.
- After the last zip, each report row whose item Purview did not export gets a record as in
  `export index`, with `subject` from the row's title, `internetMessageId`, `from` (the row's
  sender as `address`, `name` `null`), `size` `null` and `document`. The run exits 4 with
  `ItemsNotExported`.
- Rows that no entry took are exit-4 reasons, `RowsUnjoined` and `PartMissing`, with
  `export index`'s messages. Before, they were lines of the summary and the run exited 0.
- With filters, only the rows that pass them count, and a row with no date that can be read
  passes `--since` and `--until`, for an entry too. With `--entry` or `--immutable-id`, only the rows with that
  entry or ID count, so an ID whose item is in a part not given is both `SelectionUnmatched`
  and `PartMissing`. A Copilot conversation's row counts among those left out.
- Every record gains `exportError`, the row's `Error detail`. `--match` marks the new
  records `unchecked`, and `--thread-dedup` never drops one.

#### Hold commands (phase 8; `hold list` and `hold get` built in PR 8.1)

`hold list` and `hold get` are built (PR 8.1), read-only, as their subsections below
describe; `--hold-id`, the `<hold>` resolution, the tightened `HoldId::parse`, the
effective scope and the hold list's parser are built with them. `hold create` and `hold
source add` are built, with or without a query (PR 8.2). Their `--team`, `--site`,
`--with-onedrive` and `--onedrive` flags, and the rules here that only those flags reach,
are built ahead of the live checks PR 8.0b and 8.0c, which run from that build: until they
pass, whether Graph accepts a site source in the form sent, reads it back with
`site.webUrl`, and accepts a group mailbox as a hold's user source is an Assumption, and
each plan with such a source says so. `hold release` is built (PR 8.3). This is
the design for phase 8 (section 11), which replaces the non-goal of section 1. The safety rules are in section 6.10, the routes in
section 4.3, the bodies in section 7.5 and the templates in section 5.5. Every Graph fact
here comes from Microsoft Learn (Docs) unless it is labelled otherwise. The pages read on
13 December 2026 were "ediscoveryHoldPolicy resource type", "Create ediscoveryHoldPolicy",
"Get ediscoveryHoldPolicy", "Update ediscoveryHoldPolicy", "Delete ediscoveryHoldPolicy",
"ediscoveryHoldPolicy: retryPolicy", "Create userSource", "Create siteSource", "Delete
userSource", "Delete siteSource", "List userSources", "List siteSources", "userSource
resource type" and "siteSource resource type" in the Graph v1.0 reference, "Manage hold policies for eDiscovery cases" and "Create holds in
eDiscovery" in the Purview documentation, and "Private channels in Microsoft Teams" and
"Shared channels in Microsoft Teams" in the Teams documentation.

**What Graph v1.0 offers for holds (Docs).**

- A hold policy (`ediscoveryHoldPolicy`) lives under a case at `…/{case}/legalHolds`. It has
  `id`, `displayName`, `description`, `contentQuery`, `isEnabled`, `status`, `errors` (a
  list of strings: "errors that happened while placing the hold"), `createdBy`,
  `createdDateTime`, `lastModifiedBy` and `lastModifiedDateTime`, and two relationships,
  `userSources` ("Exchange mailboxes") and `siteSources` ("SharePoint sites"). The v1.0
  resource lists no group source and no custodian link on a hold.
- `status` is documented as `Pending`, `Error` or `Success`: "The hold distribution
  process is in progress", "There was an error when the hold was applied", and "The hold
  was successfully applied and is holding the specified content". The examples show
  `pending` and `success` in lower case, so the tool compares them ignoring ASCII case
  (Derived).
- Create is `POST …/legalHolds` with `displayName` (required), `description` and
  `contentQuery` (both optional), answered `201 Created` with the policy. The example
  answer has `isEnabled: true`, `status: pending` and an empty `errors`.
- A user source is added with `POST …/legalHolds/{hold}/userSources`, body `email` ("SMTP
  address of the user") and `includedSources`, where "Only `mailbox` is applicable for user
  sources". A site source is added with `POST …/legalHolds/{hold}/siteSources`. Its
  parameter table gives `site` as a String holding a URL, while its example sends
  `{"site": {"webUrl": …}}`, the shape the tool already sends for a search's site source
  (Observed, PR 7.0). Both answer `201 Created`. Neither example body carries
  `@odata.type`, unlike a search's additional source.
- A source's `holdStatus` is `notApplied`, `applied`, `applying`, `removing` or `partial`.
- Update is a `PATCH` of `contentQuery` and `description` only. `isEnabled` is not
  updatable in v1.0, and the v1.0 reference documents no call for the portal's reversible
  "Turn off".
- Delete is `DELETE …/legalHolds/{hold}` with no body, answered `204 No Content`.
  `DELETE …/userSources/{id}` and `DELETE …/siteSources/{id}` remove one source, also
  `204`.
- `POST …/legalHolds/{hold}/retryPolicy`, with no body, answered `204`, "Trigger[s] a retry
  of an eDiscovery hold policy". The portal page says a retry "triggers the hold process to
  restamp all mailboxes and sites in the policy".
- The examples show hold ids both as a GUID with hyphens and as 32 hexadecimal digits, so a
  hold id cannot be told from a name by its form (Derived).
- The example `createdBy.user.id` holds a display name, not an object id, so `createdBy`
  cannot show that the signed-in account made a hold (Derived). Case records carried no
  `createdBy` at all (Observed, PR 2.6).
- The Purview pages say: a hold "might take up to 24 hours" to take effect; content is held
  "until you remove the content location from the hold or until you delete or release the
  hold"; the portal requires at least one data source; a hold policy name "must be unique
  in your organization"; every user whose content is held needs a licence with eDiscovery
  hold rights, and query-based holds need the higher tiers; a query-based hold first holds
  everything in its locations and clears what does not match every seven to fourteen days
  (except where more than five holds of any type apply to a location, when it clears
  nothing),
  and always holds partially indexed items; "Holds don't support tenant-wide data sources".
- On release, the Purview pages say: "When you delete a hold policy, you remove all
  associated holds and release all sites and mailboxes. This action might result in
  permanent deletion of any content currently being preserved." After a mailbox, site or
  OneDrive is removed from a hold, a delay hold keeps its content for 30 days; and "A delay
  hold is also applied to content locations on hold when you close an eDiscovery case
  because holds are turned off when a case is closed." That a delay hold also follows the
  deletion of a whole policy is an Assumption: Learn states it for those two cases only.
- To hold a team's channel conversations and files, the Purview pages say to hold both the
  team's group mailbox and its SharePoint site; chat files are in the sharer's OneDrive; a
  hold on a team does not hold its members' mailboxes or OneDrives. That advice covers a
  team's standard channels: "Each private channel has its own SharePoint site" and "Each
  shared channel has its own SharePoint site" ("Private channels in Microsoft Teams",
  "Shared channels in Microsoft Teams"), so a hold on the team's site is not claimed to
  hold those channels' files (Derived); each channel site is named on its own. Where private and
  shared channel messages are kept, the Learn pages disagree (a dedicated mailbox, or the
  group mailbox), and this design does not depend on it.
- "If you select a subsite, the hold is placed on the parent SharePoint site instead"
  ("Create holds in eDiscovery").
- Reading sources back: "List userSources" shows each user source with `email`,
  `includedSources` (the example reads `mailbox,site`, though only `mailbox` may be sent)
  and `siteWebUrl` (the person's OneDrive); "List siteSources" shows each site source with
  `site.webUrl` inline. "siteSource resource type" lists no URL property and makes `site` a
  relationship, so whether the URL comes without `$expand=site` is Not checked beyond that
  example.
- "Delete ediscoveryHoldPolicy" documents no conditional request (no `If-Match` or ETag).

**Keys.** `<case>` as in section 3.4. A hold is named in one of two ways:

- `--hold-id ID` matches only a policy's `id`, never a name. `hold source add` and `hold
  release` take only this form, and every command the tool prints (a `resume`, a notice, a
  `CaseHasHolds` message) uses it, so an id that once named a deleted hold can never select
  another hold whose `displayName` happens to equal it.
- `<hold>`, on `hold get` only, is an id or an exact `displayName`. Because an id cannot be
  told by its form, it is resolved through the case's hold list, read to its last page: one
  policy's `id` or one policy's name (compared whole, with case) selects it; none fails with
  `HoldNotFound`; several, or one policy's id and another's name, fail with `AmbiguousHold`,
  listing ids and creation dates, never a name. A name match prints `notice:` with
  the id.

Either way the list must read cleanly: an entry that is not an object, or whose `id` is
missing, empty or not a string, refuses the lookup (`HoldPrecheckFailed`). A lookup that
compares names, `<hold>` on `hold get` and `hold create`'s name check, also refuses when an
entry's `displayName` is missing or neither a string nor `null`, as an unreadable name
refuses `case create`'s and `search create`'s name checks (`commands::split_by_name`); a
`--hold-id` lookup compares ids only and does not. The policy is then read by its id, and an answer
with another `id` refuses, as `commands::resolve_case` does for a case. From then on the
command uses the id alone: every later read, the recheck and the write.

`HoldId::parse` is tightened in PR 8.1: non-empty, not `.` or `..` (refused today, and
still refused), at most 128 characters, and no white
space, control or invisible character, `/`, `\`, `?`, `#`, `%`, `{` or `}`, and no leading
`-`, so that an id can never read as an option. It must also be shown as it is
(`commands::shown_as_sent`), since plans and preflights name a hold by its id: a
token-shaped id would be shown redacted. `ReviewSetId::parse` follows the same rules.
Settled after PR 8.0a (maintainer, 14
December 2026): the hold id bound from a create's `201` answer must be a hyphenated GUID,
the form observed (Observed, PR 8.0a; `HoldId::is_hyphenated_guid`). Any other id is
treated like an unreadable answer: no source is sent, nothing is read back, the command
exits 4 with `SourcesIncomplete`, and the id is never shown. The reason says that whether
a hold was created, and what it holds, is not known, and gives `hold list` (with the
signed-in account) and then `hold get` to check under the release rule.
`HoldId::parse` itself stays opaque for reads (`hold list`, `hold get`, `--hold-id`), so
that existing holds of any safe form stay readable. A
hold id printed in a command goes through `shell_word` (`commands/operation.rs`), as other
printed values do, and is attached with `=` (`--hold-id=<id>`), as `--account=` is printed
today (section 3.3).

**Effective scope.** What a hold covers is its sources as read, not its intended list. A
source's kind comes from the collection it was read from: an entry of `userSources` is a
user source and an entry of `siteSources` a site source. The "List userSources" and "List
siteSources" examples carry no `@odata.type` (Docs), so none is required; one that is
present and names the other kind, or any other type, means the scope cannot be
established. Each entry must be an object with a non-empty string `id`. A user source
gives `email`, `includedSources` (split at commas, compared as a set, each value `mailbox`
or `site`) and, when the set holds `site`, `siteWebUrl`; a site source gives
`site.webUrl`. Anything else missing or unknown means the scope cannot be established
(`HoldScopeUnverified`): `hold get` reports it; `hold source add` and `hold release`
refuse. PR 8.1's tests read both shapes, with and without `@odata.type`, and one with a
conflicting type.

**The subject of a hold write.** One field set, used alike by the release digest, the
recheck of `hold source add` and `hold release`, and the plan's "changed" rule: the hold's
`id`, `displayName`, `description`, `contentQuery` and `isEnabled`, and, for each source,
its kind, `id`, and the scope fields above (`email`, the `includedSources` set and
`siteWebUrl`, or `site.webUrl`), sorted by kind and `id`. Fields that change while a hold
is applied are left out: `status`, `errors`, each source's `holdStatus`,
`lastModifiedBy`, `lastModifiedDateTime`, `createdBy` and `displayName` of a source. The
plan shows `status`, `errors` and every `holdStatus` as read, but a change in them neither
changes the digest nor stops the command.

**Whose hold.** The tenant's eDiscovery administrators are a few trusted people, and the
design does not guard against one of them (maintainer's decision of 13 December 2026). Any
hold in an active case may be read, extended from its own list, or released; the tool does
not require that it placed the hold. `naming.marker` in a hold's description is shown as
information (`MARKED`, and a line in each plan), never as a condition.

##### `purview hold list <case>` (read; built in PR 8.1)

`GET …/{case}/legalHolds` to its last page, then `GET …/legalHolds/{id}` for each listed
hold, one at a time. The list answer gives every hold `"status": null` and `"contentQuery":
""`, even a query hold whose read by id gives both (Observed, `docs/api-notes.md`, "PR
8.0a and 8.0d"), so `STATUS`, `ENABLED` and `QUERY` come only from the read by id, and an
answer that carries another id, or is not an object, counts as a read that failed.
Columns: `ID`, `NAME`, `STATUS`, `ENABLED`,
`CREATED`, `MARKED` (whether the description holds `naming.marker`, for information) and `QUERY` (cut to 80 characters in the
table, `(all content)` when missing, `null` or blank in the read by id, `(unreadable)` when of another type). JSON `results` is each hold's record as its read by id returned it, with the
changes of section 3.5's read commands. A list that stops before its
last page is exit 4 with `ListIncomplete`, the pages read kept, as `case record` does.
A hold that cannot be read by its id (a failed read, an answer that is not an object or
carries another id, or a listed id that `HoldId::parse` refuses) is shown with `STATUS` and
`ENABLED` `?` and `QUERY` `(unread)`, never `(all content)`; its JSON entry is the list's,
without `status`, `contentQuery` and `isEnabled`, which come only from the read by id, and
with `readError` (`{"code", "status"}`, Graph's code and HTTP status, or `HoldNotRead` and 0
when no read was sent or the answer was refused); each is a stderr warning by code and
status only and a `HoldNotRead` reason, exit 4. The warning and the reason name the hold by
its id only when the id is a hyphenated GUID, the form Graph gives (Observed, PR 8.0a), and
otherwise by its position in the list, since an opaque id can hold tenant text. A broken
sign-in on a read by id is the command's error.

##### `purview hold get <case> (<hold> | --hold-id ID)` (read; built in PR 8.1)

The policy, read again by id, with its `userSources` and `siteSources` read to their last
pages and put on the record under those names, as `search get` does for a search's sources.
A list that cannot be read, or stops early, is a warning and is removed from the JSON. The
record gains:

- `scope`: the effective scope above, or `null` with a reason when it cannot be established;
- `sourceCheck`, when the description holds a hold's intended list: one entry per listed
  source, `present`, `conflicting`, `absent` or `unread`, each with its read-back
  `holdStatus`, and the read sources the list does not hold. A listed mailbox is `present`
  when a user source has its `email` (ignoring ASCII case) with `includedSources` exactly
  `mailbox`, and `conflicting` when a user source has its `email` with any other
  `includedSources` (Learn's "List userSources" example reads `mailbox,site`, Docs); a
  listed OneDrive or site is `present` when a site source has its URL as `site.webUrl` in
  `sources::SiteUrl` form (Assumption until PR 8.0a and 8.0b read them), and a listed
  OneDrive is `conflicting` when no site source has it but a user source whose
  `includedSources` holds `site` gives it as `siteWebUrl`, since that source already covers
  it in another shape. `absent` needs both lists read to their
  last page and no source with the listed address or URL, whatever its type; a list that
  is not, or a source with that address or URL typed as another kind, is `unread`.
  `conflicting` is never `absent`: `hold source add` refuses it, as `search source add`
  refuses a user source of another shape (`conflicting_user_source`, `commands/search.rs`);
- `effective`: `true` only when both source lists were read to their last page, the scope
  above is established, at least one source was read, `status` is a string equal to
  `Success` (ignoring case), `isEnabled` is `true`, `errors` is an array and empty, and
  every source reads `holdStatus: applied`; otherwise `false` with the reasons (`Pending`,
  `Error`, disabled, errors, no source, a source `applying`, `notApplied`, `partial` or
  `removing`, a list unread, the scope unverified). A field that is missing or of another
  type, or a value the tool does not know, is a reason too (`unreadable`), so an unknown
  never reads as effective. It describes the policy's own report, not what each workload
  has done (Docs: up to 24 hours).

Tenant text goes under keys of `output::UNTRUSTED_KEYS`: `displayName`, `description` and
`contentQuery` already, and `errors`, `email`, `siteWebUrl` and `webUrl`, which PR 8.1 adds,
so that a source's address or URL is wrapped wherever Graph's record puts it (the intended
list's entries stay under `namedSource`). Adding the three address keys also wraps them in
`search get`'s source lists, which is wanted; PR 8.1's canary tests cover each key in `hold
list`, `hold get` and `search get`. PR 8.1 also adds `createdBy`, `lastModifiedBy` and
`closedBy` (which `CaseRecord` carries): Learn's Get example puts a display name in
`createdBy.user.id` and `lastModifiedBy.user.id` (Docs), so every string under those
identity sets is wrapped, on holds, sources, cases and the other records that carry them,
`userPrincipalName` included; the unit test in `output.rs` that asserts
`createdBy.user.userPrincipalName` is not wrapped changes with it. Its canaries are
`createdBy.user.id` and `lastModifiedBy.user.id` in `hold list`, `hold get` and `search
get`. A record's or source's own `id` is not under those keys and
stays unwrapped. The human view lists each source with its kind, position, `holdStatus`
and address or URL, shown as other tenant text is.

As built in PR 8.1 (`src/holds.rs`, `src/commands/hold.rs`):

- `scope` is `{"users": [{"id", "email", "includedSources": [...], "siteWebUrl"?}],
  "sites": [{"id", "webUrl"}]}`; when it cannot be established it is `null` and
  `scopeReason` names the first source that fails, by kind and position, or the list not
  read.
- `sourceCheck` is `{"listed": [{"source": "mailbox #1", "namedSource", "state", "id",
  "holdStatus"}], "unlisted": [{"source": "user source #2", "id", "holdStatus"}]}`. Its
  states are `present`, `absent`, `unread`, and `conflicting`: for a listed mailbox, a user
  source with the listed address whose `includedSources` is not exactly `mailbox`, as
  `search source add` tells a conflicting user source from a missing one; for a listed
  OneDrive that no site source has, a user source whose `includedSources` holds `site` and
  whose `siteWebUrl` is the OneDrive's URL in `SiteUrl` form, even when that source was
  already matched to the listed mailbox. Every other source read is matched at most once.
  `absent` needs both lists read to their last pages: while either is unread, a listed
  source not matched is `unread`, and so is one that a source in either list names by
  address or URL under an `@odata.type` other than its list's, and a listed OneDrive that a
  user source gives as `siteWebUrl` with an `includedSources` that cannot be read. A hold list that gives one address (ignoring ASCII
  case) under two mailbox or team entries is malformed. A source in the listed source's
  own list, typed as that list's kind or untyped, that gives no readable address (a user
  source's `email`) or URL (a site source's `site.webUrl` in `SiteUrl` form) leaves the
  listed source `unread`, never `absent`, since it could be that source (built with the
  rest of PR 8.2: a site source read without `site.webUrl`, which PR 8.0b checks, would
  otherwise show a listed site absent). A source's `id`, `email`,
  `siteWebUrl` or `site.webUrl` that holds only white space counts as missing, so the
  scope is `null` and `effective` false. A description with a hold-list marker but not exactly one
  well-formed list gives `sourceCheck: null` and a warning.
- `effective` is a boolean, with `effectiveReasons` (fixed text, empty when `true`). It
  also needs at least one source and an established scope, and it fails closed: a
  `status`, `isEnabled`, `errors` or `holdStatus` that is missing or undocumented is a
  reason. `status` is compared ignoring ASCII case (Derived); `holdStatus` must be one of
  the documented values exactly (`notApplied`, `applied`, `applying`, `removing`,
  `partial`), so `APPLIED` is a value the tool does not know.
- A source list that cannot be read is a warning naming the list and the error's code and
  HTTP status only; one that stops after a page is a warning giving how many entries were
  read and that the list is left out of the JSON and the table.
- The hold list read for the lookup must be complete: a later page that fails, or a list
  that stops early, is `HoldPrecheckFailed`, by code and status only; a first page that
  fails is Graph's error, as in the case and search lookups. Every hold read drops Graph's
  own message from its error (`without_graph_message`), since it can quote tenant text.
  The notices of a case or hold matched by name are written only after the hold and its
  source lists have been read (for `hold list`, after each listed hold's read by id), so a failure under
  `--json` leaves stderr empty; a case found by name loses Graph's message too. For `<hold>`, as
  `split_by_name` does, a `displayName` that is missing or neither a string nor `null`
  refuses the lookup too. A listed id that `HoldId::parse` refuses is `HoldPrecheckFailed`
  when it is the one matched, and `?` in an `AmbiguousHold` message; an unmatched one is
  ignored. An `AmbiguousHold` message gives each candidate's id and creation date, and no
  status, since the list answer leaves `status` `null` (Observed).
- `HoldId::parse` trims nothing and still refuses `.` and `..`.
- `hold list` shows an entry with no id as `?` (with an unknown status and query, exit 4),
  leaves out entries that are not objects with a warning, and fails on a first page that cannot be read, as `search list` does.

##### `purview hold create <case> (--person ADDRESS | --team TEAM | --site URL)... [--with-onedrive] [--name NAME] [--description TEXT] [--requester TEXT] [query flags]` (write: create)

Places one hold policy and adds every named source to it under one approval.

- **Sources.** `--person`, `--team` and `--with-onedrive` take the values, checks and
  directory lookups of `search create` (section 3.5, phase 7, `commands/directory.rs`:
  `find_person`, `find_team`), with the same refusals (`SourceRefused`, naming the flag and
  its position, never the value). The fixed sentence for a person not found speaks of
  searching an inactive mailbox in the portal; holds get their own: such a person cannot
  be named here, and a hold on their inactive mailbox is placed in the Purview portal. `--site` is checked locally only (the URL form of
  `sources::SiteUrl`); no directory or site read confirms it exists. It must name a site's
  root (`SiteUrl::is_site_root`): in `SiteUrl` form, a path that is empty or exactly two segments whose first is
  `sites` or `teams` (ignoring ASCII case); `SiteUrl` holds no percent escape, so each `/`
  is a segment boundary. The same rule applies on read-back: a hold's site source whose
  `site.webUrl` names neither a site's root nor a OneDrive (`/personal/<one segment>`)
  leaves the hold's scope unestablished (`hold get` `scope: null`, `hold release` and
  `hold source add` `HoldScopeUnverified`), and leaves a listed site or OneDrive `unread`,
  never `absent`, in the source check. Any other
  path, a subsite's included, is refused
  (`SourceRefused`, naming `--site #N`), because selecting a subsite places the hold on the
  parent site instead (Docs, above), so the plan would name a narrower location than the one
  held. Whether Graph refuses or widens a subsite URL is Not checked; subsites stay out of
  scope. A site under another managed path is placed in the
  portal. At least one source of
  any kind is required: a hold has no tenant-wide scope to fall back to (Docs), so a site
  alone holds that site and nothing else. A person's mailbox is a `userSource` with the
  user's `mail` (a read user source's own `id` is not the user's object id, Observed, PR
  8.0a, so sources are matched by address, never by id); a team's group mailbox is a `userSource` with the group's mail; a OneDrive
  (looked up through `mySite`, never typed) and a site are `siteSource`s. `--team` ships
  only if PR 8.0c observes Graph accepting a group mailbox as a hold's `userSource` and
  reading it back usably, and `--with-onedrive` and `--site` only if PR 8.0b does the same
  for a site source (Assumption until then; a group mailbox is Observed only as a search's
  additional source, #89). A `hold create` that names a `--team` must name at least one
  `--site` too, or it refuses (`SourceRefused`, naming `--team #1`): a team's channel files
  are in its SharePoint site, which only `--site` holds (Docs), and looking the site up would
  need a directory read and a permission the app does not have (settled 14 December 2026,
  section 12.5, question 3). The tool does not check that the site is the team's; the plan
  says so.
- **Query (optional).** Without query flags, `hold create` sends no `contentQuery`, so the
  policy holds all content in its sources (Docs: "To hold all content in the specified
  locations, leave contentQuery blank"). With them, it sends the query they build as
  `contentQuery` and holds what matches, with the exceptions below (Docs: "KQL query that specifies content to be
  held in the specified locations"). The flags are `search create`'s query flags (`--term`,
  `--participant`, `--since`, `--until`, `--kind`, `--exclude-from` and `--kql`; its
  `--exclude-copilot` and `--only-copilot` are not flags of `hold create`, below), built by `kql::build` and parsed by `kql::parser` as for a
  search, before sign-in, so a query the parser cannot read (`KqlNotUnderstood`) or that
  holds a web address is refused as it is for a search. The generic-query refusal of
  section 6.3 does not apply: it exists to stop a search from collecting too much, and for
  a hold the risk runs the other way, since a narrow query preserves too little. So
  `--allow-generic` and `--agreed-term`, which only change that verdict, are not flags of
  `hold create` (settled 14 December 2026, section 12.5, question 2). What the Purview pages
  say about a query-based hold (Docs, above): it needs a higher licence tier; it first holds
  everything in its locations and clears what does not match every seven to fourteen days,
  unless more than five holds apply to the location; it always holds partially indexed
  items; and conditions other than date, participant and type do not apply reliably to
  encrypted or partially indexed items. The plan therefore shows the query, says that
  content outside it is not kept except in a location where more than five holds apply
  and except partially indexed items, which are always kept, and warns more strongly when
  the query relies on keywords: any word or phrase, and any `subject:` restriction,
  anywhere in the query, under a `NOT` included, since an excluding keyword decides what
  is cleared as much as an including one does (Derived). Only `participants:`, `from:`,
  `to:`, `cc:`, `bcc:`, `sent`, `date` and `kind:` count as the reliable conditions
  (section 6.10).
  - `itemclass:` is refused in a hold's query, in `--kql`, before sign-in
    (`HoldQueryRefused`, naming the flag and the construct), and `--exclude-copilot` and
    `--only-copilot`, which only write it, are not flags of `hold create`,
    until #34 observes what the restriction does in a search: a hold that clears what it
    was meant to keep cannot be undone, and a search can be rerun (settled in this
    design's review; `docs/api-notes.md`, #34).
  - `NEAR(n=N)` is refused in a hold's query the same way (`HoldQueryRefused`, naming
    the column of `NEAR`): its live check covered a search only (settled in the NEAR PR,
    #127).
  - A hold with any `--site` or `--with-onedrive` source, and so every hold with a
    `--team`, takes only `--term` and `--kql` as query flags; `--participant`,
    `--exclude-from`, `--kind`, `--since` and `--until` are refused before sign-in
    (`HoldQueryRefused`, naming the flag), because they build `participants:`, `from:`,
    `kind:` and `sent` restrictions. Purview lists those, with `to:`, `cc:`, `bcc:` and
    `itemclass:`, under "Searchable email properties", and a site's dates under
    "Searchable site properties" as `Created` and `LastModifiedTime`, which the guard does
    not parse (Docs, "Keyword queries and search conditions for eDiscovery"); so they do
    not select documents (Derived). The plan of such a hold warns that `sent`,
    `participants:`, `from:`, `to:`, `cc:`, `bcc:` and `kind:` in a `--kql` query do not
    select files, and that no date restriction the tool accepts is known to select files:
    the page documents `date` only as a condition of the portal's condition builder,
    covering a message's creation date and a document's last-modified date, not as a
    keyword property (Docs), so whether `date>=` in `--kql` narrows a site is an
    Assumption that PR 8.0b checks. Each of `date>=` and `date<=` in the query of such a
    hold is refused unless a later comparison (not PR 8.0b, below) passes that operator over
    known documents on both sides of a cutoff
    (`HoldQueryRefused`), because a file the restriction cannot match is not held. How a
    hold applies a query to a site is Not checked until PR 8.0b, which places one.

  The query's SHA-256 is recorded in the hold's intended list (below), so that `hold source
  add` can tell that the hold still holds what its plan showed. One rule says when a hold
  has no query, everywhere in phase 8: its `contentQuery` is absent, `null`, or a string
  that is empty or holds only white space (as `src/holds.rs` reads text); any other string
  is a query, compared byte for byte, and any other type is unreadable. The create's answer must
  echo the `contentQuery` sent, byte for byte (no query, by that rule, when none was
  sent), and so must the read after the series; anything else stops the series before any
  source is sent, or is an exit-4 reason after it (`QueryChanged`, "Sending" and "Result"
  below), since the hold would not hold what was approved. A hold's create echoed a query
  byte for byte, and gave `contentQuery` as an empty string when none was sent (Observed,
  PR 8.0a, `docs/api-notes.md`).
- **The case.** Any active case; the tool does not require that it created the case.
- **Name and description.** `--name`, or `naming.hold_name`; `--description`, or
  `naming.hold_description` (section 5.5). `naming.marker` is added to the description when
  it is not there, then the hold's intended list between `[[purview-hold-sources v1:` and
  `]]`. The hold list is its own type (`holds::HoldList`, in `src/holds.rs`), with its own
  marker and parser: it allows a list of sites only, while `sources::IntendedList`, which
  the search action preflight relies on (section 6.4), keeps requiring a mailbox. The two
  share only the entry format (`mailbox <object id> <mail>`, `team <group id> <mail>`,
  `onedrive <object id> <url>`, `site <url>`). A hold list may also open with one `query
  sha256:<64 lower-case hexadecimal digits>` entry, the SHA-256 of the UTF-8 bytes of the
  `contentQuery` sent; a list without it records a hold with no query. PR 8.1's parser
  reads such a list as malformed; no hold made by this tool exists before PR 8.2, which
  teaches `HoldList` the entry and gives `hold get`'s `sourceCheck` a `query` field
  (`matches`, `changed`, `unreadable` for a `contentQuery` that is neither absent, `null`
  nor a string, or `null` when the list records none and the hold has none). The checks
  come in two steps, because `check` runs before sign-in and before the case is resolved.
  In `check`: the hold templates are checked against the variables a hold has
  (`{requester}`, `{user}`, `{yyyy_mm}`, `{utc_date}`, `{utc_hhmm}`, `{case_short}`,
  `{marker}`), and `{topic}`, `{query_summary}` and `{action}` are refused there, not at
  render time; and the literal inputs of the description, `--description`, `--requester`,
  the `naming.hold_description` text and `naming.marker`, are refused when one holds `[[purview-sources` or
  `[[purview-hold-sources`. In `plan`, once the case is resolved (`{case_short}` needs its
  id; a case given by name needs a read) and before the hold list or the directory is read,
  the rendered description is checked the same way, as `search create` checks
  its rendered description and `naming.marker` at the start of its `plan`
  (`SearchCreate::description`, `commands/search.rs`). A regression test keeps a search description holding a site-only
  list refused by the search parser, and a hold list never accepted as a search's list.
- **Preflight.** Read the case (it must be `active`); list the case's holds to the last page and
  refuse `HoldNameInUse` on an exact name match, listing ids and creation dates, and
  `HoldPrecheckFailed` when an entry's `displayName` is missing or neither a string nor
  `null` (as `search create` refuses unreadable names); look up
  every person and team in the directory. Graph's rule that a hold name is unique across the
  organisation cannot be checked from one case's list (Docs; Derived), so the default
  template holds the case's id and the time (section 5.5). A name a hold in another case
  has is refused by Graph with 409, code `Conflict`, and a message that repeats the name
  (Observed, PR 8.0d); `hold create` turns that answer into `HoldNameInUse` (exit 1, HTTP
  status 409) with a fixed message that drops Graph's, and sends no source. The plan warns
  that it cannot check other cases. Any other definitive refusal (a 4xx other than 408 and
  429, section 4.3) created nothing; a 408, 429 or other unclear answer is
  `WriteOutcomeUnknown` with candidates, as below.
- **Plan.** The account, the case id, the name, the description, and every request: the
  create `POST` and one source `POST` per source, each with its kind, position and address
  or URL (section 6.2's series, with `{hold}` in place of the policy id). Effects and
  warnings are those of section 6.10. Approval needs the case's display name typed at a
  terminal, or `--yes`. The default `naming.hold_name` holds the time, so, as for `report`,
  the human plan of a run without `--name` prints the `--name` and `--expect-digest` to give
  a later run (section 6.2). `--kql` is trimmed and checked as the other text sent (no
  control or invisible character, a line break included), since the create's answer must
  echo the query byte for byte.
- **Recheck.** After approval and before the create, the case is read again by id and must
  still be active, the case's hold list is read again to its last page and must still hold
  no hold with the planned name (`HoldNameInUse` if one appeared), and each `--person`
  (with `--with-onedrive`, their OneDrive) and each `--team` is looked up again and must give
  the plan's hold list exactly; a `--site` is not looked up. Any other difference, or a
  read that fails, is `HoldChanged` and nothing is sent; a broken sign-in stays its own
  error.
- **Sending.** The create, then each source in order, from the
  runner's one `send_write` call. `{hold}` is bound to the `id` of the create's answer
  body, checked as a `HoldId`; a create without a usable id stops the series and exits 4.
  The `Location` header of the create and of each source request is never read or
  followed: in PR 8.0a it named a host other than Graph's origin, in key form with
  `ediscoverycases` in lower case (Observed), so section 4.4's rule would refuse it, and
  section 4.4 allows no request outside the Graph origin. Before
  `{hold}` is bound, the answer's `contentQuery` is compared with the one sent (no query,
  by the rule above, when none was sent); a mismatch stops the series there, with no source request
  sent, and exits 4 with `QueryChanged` and the hold's id, so that no source is placed
  under a policy other than the one approved. The hold then exists with no source sent;
  the result gives the release rule (`RELEASE_ADVICE`, "Replacing a hold" below), under
  which a hold is removed without a replacement only once `hold get` shows it holding no
  source.
- **Result.** The policy as read once after the series, with `sourceOutcomes` as for
  `search create`: `{"source": "mailbox #1", "sent", "status"?, "code"?, "readBack",
  "holdStatus"}`, and `effective`. `holdStatus` and every state below come from that read,
  never from a source request's answer: in PR 8.0a a user source's `201` answer read
  `holdStatus: applied`, and `hold get` a minute later read the same source `notApplied`
  under a pending policy (Observed), so the answer is no evidence that the hold applies. The result fails closed: it exits 0 only when every
  source is present, the policy was read after the series, its scope is established,
  `status` is a string equal (ignoring ASCII case) to `Success` or `Pending`, `isEnabled`
  is `true`, `errors` is an empty array, and every source's `holdStatus` is a string among
  `applied`, `applying` and `notApplied`, with `notApplied` allowed only while `status` is
  `Pending`. Anything else is exit 4 with an `outcome` reason each: a source not present, a
  policy not read, a scope unverified, `status` `Error`, missing, not a string or unknown,
  `isEnabled` not `true`, `errors` missing, not an array or not empty, a `holdStatus` of
  `partial` or `removing`, missing, not a string or unknown, and a `notApplied` source
  under `status` `Success`, since Graph defines `notApplied` as not held (Docs), and a
  `contentQuery` on the final read that is not the one sent (`QueryChanged`), and a
  description on the final read that does not hold exactly the hold list written
  (`SourcesUnverified`; Graph's limit on a description's length is not documented, and the
  tool sets none). With that reason the result does not advise `hold source add`, which
  works only from the list. It says to add a missing mailbox in the Purview portal only
  when the policy read back has `isEnabled` `true` and the query is the one sent; when the
  query differs (`QueryChanged`) it gives only the release rule (`RELEASE_ADVICE`,
  "Replacing a hold" below), and for a hold that reads disabled, or whose `isEnabled`
  cannot be read, it gives neither. A create answer whose id is not a hyphenated GUID is
  reported without the id, and the hold is not said to hold anything or nothing, since it
  was not read back. The pending
  states are allowed because the hold may take up to 24 hours (Docs); the result says so,
  and gives `purview hold get <case-id> --hold-id=<hold-id>` to check it later. Exit 0
  therefore means nothing reads as failed, not that the hold is effective.
- **Unclear outcomes.** An unclear create lists the case's holds with the planned name, as
  candidates (by name, since a hold's `createdBy` cannot identify an account: in PR 8.0a
  `createdBy.user.id` held the creator's display name and `displayName` was `null`,
  Observed), and exits 1 with `WriteOutcomeUnknown`. An unclear source request stops the series, reads the sources back and exits
  4 as section 6.2's "Stopping part way" says.

As built with the rest of PR 8.2 (`src/commands/hold_write.rs`), ahead of PR 8.0b and 8.0c:

- Each listed source is one request in the list's order (mailboxes, teams, OneDrives,
  sites): a person's or a team's mailbox is `AddHoldUserSource` with `{"email",
  "includedSources": "mailbox"}`, a OneDrive or site `AddHoldSiteSource` with `{"site":
  {"webUrl"}}` (`model::requests::HOLD_SITE_FORM`), and `{hold}` is bound in both from the
  create's answer.
- The effects name each source by kind, position and directory object id; a site is "a
  site given with --site". Addresses and URLs reach the plan only in the request bodies
  and the description, under keys `--wrap-untrusted` wraps.
- A plan with a team carries section 6.10's team warning and one saying that Graph
  accepted a group mailbox on a hold and read it back present (Observed in field use) and
  that whether it reaches `applied` is not checked yet (PR 8.0c); a plan with a site or
  OneDrive one saying the same of a hold's site sources (PR 8.0b), and with a query the
  warning that mail-only restrictions in `--kql` keep no file.
- A mail-only query flag on a hold with a site or OneDrive is refused naming the first of
  `--participant`, `--exclude-from`, `--kind`, `--since` and `--until` given; a `date>=` or
  `date<=` by its column and operator, in `hold create` and in `hold source add`'s check of
  the hold's query. `hold source add --site` takes `--site` (no position) in its messages.
- `--with-onedrive` needs a `--person`. A `--site` that is a `--person`'s OneDrive, two
  people with one OneDrive URL, two `--team`s naming one group, and a person and a team
  with one address are refused (`SourceRefused`), by position where there is one.
- `hold source add` matches a person, OneDrive or team in the list by kind and directory
  object id, a site by URL, then requires the directory's address or URL to equal the
  listed one; the recheck after approval does the same.

##### `purview hold source add <case> --hold-id ID (--person ADDRESS [--onedrive] | --team TEAM | --site URL)` (write: create)

Adds one source that the hold's intended list holds and a complete read shows absent, under
its own approval, as `search source add` does for a search (section 3.5).

- The case must be active, and the hold must hold exactly one well-formed hold list, else
  `SourcesUnverified`: the command adds only what a create plan already showed.
- The hold must read `isEnabled: true`, and its `contentQuery` must be what its hold list
  records: no query (`hold create`'s rule) when the list records none, or a string whose SHA-256 is the
  list's `query` digest. Otherwise the command refuses (`HoldNotAddable`), because the hold
  no longer holds what its plan said (its query was changed in the portal, or a query
  was added or removed), or reads disabled. A disabled hold is not said to hold nothing:
  a release can be asynchronous or partial (Docs), so the message says only that it reads
  disabled (or that `isEnabled` cannot be read) and that whether it still preserves
  content is not confirmed.
- It refuses a source not in the list, one already present, one whose `sourceCheck` reads
  `conflicting` (a user source with the listed address but other `includedSources`, or a
  listed OneDrive given as a user source's `siteWebUrl`; Graph
  refuses a second user source for one mailbox on a search, Observed, and one on a hold is
  Assumption), a person or team whose
  directory object id or `mail` is no longer the listed one, and a scope that cannot be
  established (`SourceRefused`, `HoldScopeUnverified`). `--site` gets the local URL check
  only, the site-root rule of `hold create` included.
- Approval needs the case's display name typed at a terminal, or `--yes`.
- After approval the case, the hold, both source lists and, for a person, team or
  OneDrive, the directory entry are read again, as `search source add` rereads them
  (`commands/search.rs`): a case no longer active, a subject other than the plan's (above), the source now present or
  conflicting, or a
  directory entry that no longer gives the listed id and address refuses with
  `HoldChanged`.
- The request's `Location` header is never read or followed (it named another host in PR
  8.0a, Observed). After a `201` the policy is read again by its id, then both source lists
  to their last pages, and the result is built from those reads, never from the request's
  answer, which read `applied` in PR 8.0a a minute before a read gave `notApplied`
  (Observed). It fails closed as `hold create`'s does: the policy's `status`, `isEnabled`,
  `errors` and `contentQuery` (against the list's digest, `QueryChanged`), the scope, and
  every source's `holdStatus`, each failure an exit-4 reason, and a description that no
  longer holds the hold list planned against (`SourcesUnverified`, with `hold create`'s
  advice rules). A policy that changed between
  approval and that read (disabled, its query changed, or a source removed) is reported
  so, never as success.
- After an unclear outcome it reads both source lists once and reports the source
  `present`, `conflicting`, `absent` or `unread`, then exits 1 with `WriteOutcomeUnknown`. It never sends
  the request again; a later run sends it only if a complete read shows it absent.

This command never adds a source that is not in the list, so a hold's scope can only grow
to what its create plan showed. To hold more, create another hold.

##### `purview hold release <case> --hold-id ID [--wait] [--wait-timeout DUR] [--poll-interval DUR]` (write: state)

Deletes one hold policy, which releases every mailbox and site in it (Docs).

- **Preflight.** Read the case, which must be `active`; find `--hold-id` in the case's
  hold list and read the policy by that id, then its `userSources` and `siteSources`, each to its last page
  through paging links to that list alone. Any read that is denied, malformed or partial
  refuses with `HoldPrecheckFailed`, by error code and HTTP status only; a scope that cannot
  be established refuses with `HoldScopeUnverified`.
- **Query check.** When the description holds one well-formed hold list, the hold's
  current `contentQuery` is compared with it: `matches` when the list records a query
  digest and the query's SHA-256 equals it, or records none and the hold has no query
  (`hold create`'s rule); `changed` otherwise, and an unreadable `contentQuery` gives
  `unreadable`. A description with no hold list (a hold placed in the
  portal, say) gives `unrecorded`, and a malformed one `unreadable`. The check does not
  refuse the release, since releasing is the remedy for a hold that no longer does what
  was intended, but `changed` and `unreadable` add a plan warning ("This hold's query is
  not the one its list of intended sources records: it has been changed since it was
  placed, or the list cannot be read. Check what it holds before releasing it."), and
  `unrecorded` a line saying the query cannot be compared with an intent. The result of
  the check is part of the plan's preflight; the query itself is part of the subject, so
  the recheck below refuses a query changed after the plan.
- **Plan.** The case id, the hold's id, name, status, `isEnabled`, query (or "all
  content") with the query check, and the whole effective scope: every source with its kind, position,
  `holdStatus`, and its `email` and `includedSources` (with `siteWebUrl` when it includes
  `site`) or site URL. It says whether the description holds `naming.marker` (for
  information) and, when the hold carries a hold list, whether the scope equals it. When the
  case's hold list, already read to find `--hold-id`, shows any other hold, the plan always
  warns, whatever that hold's status reads (a hold whose series stopped part way reads
  `Success` and enabled with only its first sources) and gives the release rule,
  `RELEASE_ADVICE` ("Replacing a hold" below). It counts the other holds and gives their
  ids, with no status, since the list answer leaves `status` `null` (Observed). The warning is advisory, as "Replacing a hold" below says.
  The warnings of section 6.10 follow.
- **Untrusted text in the plan.** Every string in the plan's `preflight` that comes from the
  tenant, the hold's `displayName`, `description` and `contentQuery`, each of `errors`, and
  each source's `email`, `siteWebUrl` and `site.webUrl`, sits in a JSON object under the
  same key of `output::UNTRUSTED_KEYS` (with PR 8.1's additions), never inside a plain
  string line, as `report` puts the query in `{"contentQuery": …}`
  (`commands/report.rs`), so that `--wrap-untrusted` wraps it. The fixed text of each line
  stays a plain string. The release plan is never marked `WritePlan::with_own_text`.
- **Digest.** The request has no body, so a digest of method, path and body alone would bind
  only the case and hold ids. The release plan's digest therefore also covers the subject
  above, each field preceded by its length as in `safety::series_digest`, and the whole
  preceded by the fixed tag `purview-hold-subject-v1`, so that no subject digest can equal a
  series digest or a single request's. `WritePlan::release_hold` takes the subject and
  computes this digest itself; there is no separate setter, so no release plan can be
  built without its subject.
- **Approval.** The hold's display name typed at a terminal. An effective `--yes` (the flag,
  or `PURVIEW_YES=true`) approves only with a matching `--expect-digest`, at a terminal or
  not; without one the command exits 3 with `ConfirmationRequired` and the plan. This
  changes `safety::decide`, which today approves at once under `--yes` and never sees the
  expected digest (`cli`'s runner compares it before calling `decide`). `ApprovalSettings`
  gains `expected_digest: Option<String>`, and `decide` itself checks that it equals the
  plan's digest before approving a plan marked `WritePlan::requires_digest` under `--yes`;
  the runner's mismatch check stays, so a mismatch still exits 3 with `DigestMismatch`
  before anyone is asked. For a `requires_digest` plan that is not approved for want of a
  digest, `NotApplied` gains a variant (`DigestRequired`) whose JSON code stays
  `ConfirmationRequired` and whose message names `--yes` with `--expect-digest`, from a
  dry run, whether or not `--yes` was given; other plans keep today's message.
  The typed prompt names what to type (`Type the hold name to apply (…)`), so `decide`'s
  prompt text, now fixed to "case name", becomes a parameter of the plan, with its label;
  a hold whose name shows as nothing is confirmed by its id, as `case close` confirms such
  a case.
- **Recheck.** After approval and before the request, the case, the policy (by id) and both
  source lists are read again with the same refusals, and the query check is made again;
  a result other than the plan's refuses with `HoldChanged`. A subject (above) other than the
  plan's refuses with `HoldChanged` and sends nothing; a change only in `status`, `errors`
  or a `holdStatus` does not. The comparison does not depend on matching sources to the
  hold list.
- **The race that remains.** Graph offers no conditional delete (Docs, by absence), so a
  source added after the recheck is released too.
- **One hold per run.** The command takes exactly one `--hold-id`. There is no pattern, list
  or `--all`.
- **The request.** `DELETE …/{case}/legalHolds/{hold}` with no body (`WriteRoute::ReleaseHold`,
  section 4.3). Graph answers 204 with no body (Observed, `docs/api-notes.md`, "PR 8.3:
  releasing a hold"). Whether Graph needs `Content-Length: 0` on a body-less `DELETE`, as
  it did on the close `POST` (Observed, PR 2.6), is Not checked; `send_write` sends it for
  every body-less write, and each release sent with it was accepted (Observed).
- **`--wait`.** Reads the policy by id until Graph answers 404, through a path of its own in
  `poll.rs` (`Poller::until_gone`), since the existing wait treats 404 as a grace or an
  error and a 200 as progress. A 404 means only that the
  policy can no longer be read by that id; it does not show that each workload has removed
  the hold, which the delay hold and the workloads' own processing follow (Docs). The wait
  reports `policyGone`, never "released". A 200 continues the wait: Graph's `status` has no
  deletion value, though the portal shows "Pending deletion" (Docs); one released policy
  read `pending` until its 404 (Observed, `docs/api-notes.md`, "PR 8.3: releasing a
  hold"). A read with no answer,
  429 or a 5xx continues to the deadline, as the poller treats them (section 4.6); a 401
  after one refresh, 403 or any other 4xx ends the wait with exit 1 and says the state is
  unknown, since a failed read proves nothing. At the deadline (default 15 minutes) or on
  Ctrl-C the command exits 5 or 130 with `{"caseId", "holdId", "elapsedSeconds", "resume":
  ["purview --account=<email> hold get <case-id> --hold-id=<hold-id>"], "error"}`.
- **Result.** `{"deleteAccepted": true, "policyGone": true|null, "holdId", "sources":
  N}`: `deleteAccepted` after a 204; `policyGone` is `true` when the wait saw a 404 and
  `null` without `--wait`. No path gives `false`: a wait that ends without a 404 is the
  exit 5, 130 or 1 above, with its own document. After the request, the case's custodians, non-custodial data sources and
  legal holds are each read to their last page; only when all three reads are complete and
  empty (the released hold no longer listed, so not while it is pending deletion) does a
  `notice:` line say the case has no holds left and can be closed with `purview case close
  <case-id>` if that command's other checks pass (the case's marker or `--any-case`).
- **Unclear outcome.** No answer, a timeout, 408, 429 or a 5xx: one read of the policy by
  id. A 404 is reported as "the policy no longer reads"; a 200 as "still present"; a failed
  read as "unknown"; in every case the command exits 1 with `WriteOutcomeUnknown`, and the
  request is never sent again.

`case close` keeps refusing a case with any hold, custodian or non-custodial source
(`CaseHasHolds`), because closing a case turns its holds off (Docs), which would release
them without this command's checks. Built (PR 8.2): its message gives the counts, says the
tool closes only a case with none of them, and that releasing a hold, or removing a
custodian or data source and so its hold, is the case owner's decision, under the release
rule (`RELEASE_ADVICE`, "Replacing a hold" below); it instructs no removal. Built in
PR 8.3: the message also names `purview hold release <case-id> --hold-id=<id>` for each
hold, as the command that rule governs, at most ten, with the count of the rest, each id
through `shell_word`. `case::hold_counts` keeps the ids of the holds it reads for this and runs each
through `HoldId::parse` before it is printed; an id that is missing, not a string or
refused by the parse is counted, never echoed, and the message then points to `purview
hold list <case-id>` for it.

**Replacing a hold.** Removing one source from a hold is out of scope. Graph documents it
(`DELETE …/userSources/{id}` and `…/siteSources/{id}`, Docs), but each would add another
`DELETE` to the allow list, the hold list would no longer match the sources and could not be
corrected (a description update is a `PATCH`), and a mistaken removal starts the same delay
hold as a release. A hold that names a wrong source is replaced, under one rule that every
plan, result and reason of the hold writes gives (`RELEASE_ADVICE` in
`commands/hold_write.rs`, and `CaseHasHolds` from `case close`): never release or remove a
hold before a replacement is verified. The replacement is made with `hold create`, so that
its hold list can be checked; one made any other way cannot be verified by this tool, and
releasing the old hold then is the case owner's decision on their own checks. The
replacement must read `effective: true` in `hold get` (`Success`, enabled, no errors, every
source `applied`), with a `sourceCheck` that is not `null`, shows every listed source
`present` and no source the list does not hold, and whose `query` reads `matches` (`null`
only for a hold with no query; `changed` or `unreadable` fail); its list must cover every
location the old hold should have kept, and its query keep at least what the old one kept
(a hold with no query keeps everything; the tool does not compare two queries, so this is
the operator's comparison from the two `hold get` documents). A create that stopped part
way, with one source applied, does not qualify, however `effective` reads. Only a hold
that `hold get` shows holding no source may be removed in the Purview portal without a
replacement. The tool
does not enforce this order; the release plan always warns when the case holds another
hold (above).
`effective` is the policy's own report: the tool cannot show that every item stayed
preserved between the two holds, and promises no unbroken protection.

#### Review-set commands (phase 10; `review-set list` and `review-set get` built in PR 10.1, `review-set create` and `review-set add` in PR 10.2, `review-set export` in PR 10.3)

`review-set list` and `review-set get` are built (PR 10.1), read-only, as their subsections
below describe; `--review-set-id`, the `<review-set>` resolution, `ReviewSetId` and the
three read routes are built with them. `review-set create` and `review-set add` are built
(PR 10.2), with the write rules here that apply to them; their live acceptance check ran
in field use (section 11, PR 10.2). `review-set export` is built (PR 10.3), with its write
rules; it has not yet been run against a tenant. Saved queries and tags, and the write
rules for them, are designed, not built. This
is the design for phase 10 (section 11), which replaces section
1's non-goal for review sets (issue #62); analytics stay a non-goal. In field use of
v0.9.0, operations that add a search's results to a review set appeared in roughly half of
the cases a tenant listed, more cases than held an estimate, and review-set exports in
about one case in six (Observed, from `operation list` actions, counts withheld). Every
Graph fact below is from Microsoft Learn's Graph v1.0 reference (Docs) unless labelled
otherwise. The pages read on 14 December 2026 were "ediscoveryReviewSet resource type",
"Create ediscoveryReviewSet", "ediscoveryReviewSet: addToReviewSet", "ediscoveryReviewSet:
export", "ediscoveryReviewSetQuery resource type", "List queries", "Create
ediscoveryReviewSetQuery", "ediscoveryReviewSetQuery: applyTags", "caseOperation resource
type", "ediscoveryAddToReviewSetOperation resource type" and "ediscoveryExportOperation
resource type".

**What Graph v1.0 offers for review sets (Docs).**

- A review set (`ediscoveryReviewSet`) lives under a case at `…/{case}/reviewSets`, with
  `id`, `displayName` (at most 64 characters), `description`, `createdBy` and
  `createdDateTime`, and one relationship, `queries`. Its methods are list, create, get,
  update, export, add to review set, list queries and create query. No method lists, reads
  or tags one document; beta has a `files` list, which the tool does not use. Purview's
  guidance says a review set cannot be deleted from its case and items cannot be removed
  from it (Docs, as cited in `docs/proposal-holds-and-review.md`).
- Create is `POST …/{case}/reviewSets` with `displayName` (required) and `description`,
  answered `201 Created` with the review set.
- Adding is `POST …/{case}/reviewSets/{set}/addToReviewSet`, answered `202 Accepted`; the
  page says to read the operation from the `Location` header, though its example answer
  shows none. Its body has no required parameter; it lists `search` (an `ediscoverySearch`,
  "the ID of the eDiscovery search to add"), `itemsToInclude` (`searchHits`,
  `partiallyIndexed`), `additionalDataOptions` (`allVersions`, `linkedFiles`,
  `advancedIndexing`, `listAttachments`, `htmlTranscripts`, `messageConversationExpansion`,
  `locationsWithoutHits`, `allItemsInFolder`), `cloudAttachmentVersion` and
  `documentVersion` (each `latest`, `recent10`, `recent100` or `all`, default `latest`).
  The page spells the parameter `itemsToIncude` in one place, and the operation's page
  lists one more `additionalDataOptions` value, `cloudNativeHtmlConversion`, than the
  request's page does.
- Export is `POST …/{case}/reviewSets/{set}/export`, answered `202 Accepted` with the
  operation in `Location`. Its body has `outputName` ("Required"), `description`,
  `exportOptions` (bit flags: `originalFiles`, `text`, `pdfReplacement`, `tags`,
  `splitSource`, `includeFolderAndPath`, `friendlyName`, `condensePaths`; the summary and
  load files are always included, and without `originalFiles` only `tags` is considered)
  and `exportStructure` (`none`, `directory`, deprecated, `pst` and `msg`; the page says to
  use `pst` or `msg`). The example `Location` lies under `/v1.0/compliance/ediscovery/
  cases(…)/operations(…)`, not under `/v1.0/security/cases/`.
- A saved query (`ediscoveryReviewSetQuery`) has `displayName`, `contentQuery` (KQL),
  `description` and the usual identity and time fields. Create is `POST
  …/reviewSets/{set}/queries` with `displayName` (required) and `contentQuery`, answered
  201; list is a `GET` of the same path. `POST …/queries/{query}/applyTags`, with
  `tagsToAdd` and `tagsToRemove` (each a list of `ediscoveryReviewTag`), answers 202. The
  page's descriptions of the two lists are swapped ("Tags to remove from the files" under
  `tagsToAdd`).
- Operations: `caseOperation.action` includes `addToReviewSet`, `contentExport` (a review
  set's export) and `applyTags`. `ediscoveryAddToReviewSetOperation` carries the request's
  options, `reportFileMetadata` (each with `downloadUrl`, `fileName` and `size`) and the
  relationships `reviewSet` and `search`; `ediscoveryExportOperation` carries
  `outputName`, `description`, `exportOptions`, `exportStructure`, `exportFileMetadata`
  and the relationships `reviewSet` and `reviewSetQuery`.
- Each of these writes lists `eDiscovery.Read.All` as its least privileged permission.
  The tool treats every one as a write all the same: `--no-write` and a read-only session
  refuse it before sign-in. Whether Graph accepts one under `eDiscovery.Read.All` alone is
  Not checked, and no phase 10 check tries it.

**Keys.** `--review-set-id ID` matches a review set's `id` only, as `--hold-id` does for a
hold, and every command the tool prints uses it. `<review-set>`, on `review-set get` only,
is an id or an exact `displayName`, resolved through the case's review-set list read to its
last page, with `ReviewSetNotFound` and `AmbiguousReviewSet` as for holds, and
`ReviewSetPrecheckFailed` where `hold get` gives `HoldPrecheckFailed`: a later page that
fails, a list that stops early, an entry with no usable id, a matched id that
`ReviewSetId::parse` refuses or, for `<review-set>`, a name that cannot be read. A first
page that fails is Graph's error. `ReviewSetId` is an opaque path segment with `HoldId`'s
rules, tightened after PR 10.0 to the forms observed.

##### `purview review-set list <case>` (read; built in PR 10.1)

`GET …/{case}/reviewSets` through `list_partial`: a list that stops early is exit 4 with
`ListIncomplete`, as `hold list` does. Columns `ID`, `NAME`, `CREATED`, `MARKED` (the
description holds `naming.marker`, for information).

##### `purview review-set get <case> (<review-set> | --review-set-id ID)` (read; built in PR 10.1)

The review set read by id (an answer with another id refuses, and nothing more is read),
with `queries` read to its last page and put on the record under that name; a queries
list that fails or stops early is a warning by code and status and is left out of the
JSON, replacing any list Graph sent inline, as `hold get` does with a source list. As
built, `operations` is not added. An add's `reviewSet` and `search` could not be read in
any way tried (Observed, PR 10.0), so an add cannot be tied to a review set (Derived);
an export's record has no `reviewSet` (Observed, PR 10.0). If a later check shows that an operation's
relationships can be read, this command adds the case's `addToReviewSet` and `contentExport` operations for this set as `operations`:
an add with its search's id (`ediscoveryAddToReviewSetOperation` has a `search`
relationship, Docs), an export with its `reviewSetQuery` when it has one
(`ediscoveryExportOperation` has no `search` relationship, Docs). An add whose `search`
cannot be read is listed with `search: null` and a reason. `displayName`, `description`,
each query's `displayName` and `contentQuery`, and each export's `outputName` sit under
keys of `output::UNTRUSTED_KEYS`; `outputName` is already in that list, since another
client's export name is tenant text and `operation get` prints it as Graph sends it.

##### `purview review-set create <case> --name NAME [--description TEXT]` (write: create)

`POST …/{case}/reviewSets`. The case must be active. `--name` is required, at most 64
characters, checked before sign-in; the case's review sets are listed to the last page and
an exact name in use refuses (`ReviewSetNameInUse`). `naming.marker` is added to the
description. The plan's effects say: "Creates an empty review set in the case. Purview
says a review set cannot be deleted from its case (Docs)." An unclear outcome lists the
review sets with the planned name as candidates and exits 1 with `WriteOutcomeUnknown`.
Graph's message is dropped from every error of the create request, since it can echo the
name or description sent: as `cli`'s `without_graph_text` does for source requests today,
a 4xx keeps its code and HTTP status with a fixed message, and a `WriteOutcomeUnknown`
(any of section 4.3's unclear outcomes) gets a fixed reason. PR 10.2 makes that fixed
wording route-specific, since today's speaks of a source.

##### `purview review-set add <case> --review-set-id ID <search> (--teams-context | --no-teams-context) [--include-partially-indexed] [--allow-generic] [--agreed-term TEXT]... [--allow-large] [--reason TEXT] [--after-running | --allow-concurrent] [--no-wait | [--wait-timeout DUR] [--poll-interval DUR]] [--no-download] [--out DIR] [--expect-digest HEX]` (write: action)

`POST …/reviewSets/{set}/addToReviewSet` with `{"search": {"id": <search id>},
"itemsToInclude": "searchHits"}` (with `,partiallyIndexed` under
`--include-partially-indexed`), and `additionalDataOptions` set to
`messageConversationExpansion` under `--teams-context` and left out under
`--no-teams-context`. That the search is sent as an object holding its `id` follows the
parameter's type (Docs), and Graph accepted that body, with and without
`messageConversationExpansion` (Observed, PR 10.2). `messageConversationExpansion` is the
review set's form of an export's Teams context: an add of one search with it listed every
item of the add without it, plus about 1.3% more, mostly Teams messages (Observed, PR
10.2; `docs/api-notes.md`).

- **Flags.** As for `report` (section 3.5, PR 2.4): `--allow-generic` and `--allow-large`
  share one `--reason`, which either override needs and which needs one of them;
  `--agreed-term` as for every action (section 6.3); `--no-wait`, the timing flags,
  `--no-download`, `--out` and `--expect-digest`, with `estimate`'s conflicts. `--strict`
  and `--profile` are not flags of the command: with `collection` unchecked and no report
  parser for its files (below), there is nothing for them to act on until PR 10.0.
- **Preflight.** The case is active; the review set is read by `--review-set-id`; the
  search goes through the action preflight of section 6.4 (`check_search`: its scope, its
  sources against its intended list, and the guard on its current query); active
  operations of `addToReviewSet` in the case block the plan, as duplicates block an export
  (`ConcurrentOperation`), unless `--allow-concurrent`, and `--after-running` waits them
  out. The Teams context choice is required, exactly one of the two flags, as for
  `report`.
- **Size.** The size check of `report` against the search's latest estimate (section
  6.9), with `SizeFactor` as for `report`. With `--include-partially-indexed` the size
  compared is `indexedItemsSize` plus the estimate's `unindexedItemsSize` (Docs: both are
  properties of `ediscoveryEstimateOperation`), and when either is missing or not a
  number there is no verified size and the plan is refused with `VolumeUnchecked`. Over
  `max_export_size` it is refused with `TooLarge`. Either refusal is overridden only by
  `--allow-large` with a non-blank `--reason`, as for `report`, and the plan records the
  reason.
- **Plan.** The case, the review set (id, name), the search (id, name, query, sources),
  the size compared and the body.
- **Untrusted text in the plan.** As for `hold release`: every string in the plan's
  `preflight` that comes from the tenant, the review set's and the search's `displayName`,
  the search's `contentQuery`, and each source's address or URL (under `namedSource`, as
  `case record` puts them, or `email` and `webUrl`), sits in a JSON object under the same
  key of `output::UNTRUSTED_KEYS`, never inside a plain string line, so that
  `--wrap-untrusted` wraps it. The fixed text of each line stays a plain string. Every
  plan about a search gives a named source this way, as `{"source", "id", "namedSource"}`
  with no `id` for a site (`commands::named_source_line`): `Checked::scope_lines()` for `estimate`, `report` and
  `export create`, and the preflight of `search create` and `search source add`, whose
  effects name a source by its label (`mailbox #2`) or not at all. The plan is never marked `WritePlan::with_own_text`.
- **Effects.** "Copies the search's results into the review
  set. Items cannot be removed from a review set, and the review set cannot be deleted
  (Docs)." Approval needs the review set's display name typed at a terminal, or `--yes`,
  because the add cannot be undone.
- **Recheck.** After approval and before the request, as `report` rechecks: the case (still
  active), the review set (same id and `displayName`, else `ReviewSetChanged`) and the
  search are read again, with the search's preflight; the search's latest estimate is read
  again and the size check repeated, `unindexedItemsSize` included under
  `--include-partially-indexed`. As in `report`'s recheck (`commands/report.rs`), a size
  check that now blocks refuses first with its own code (`TooLarge` or `VolumeUnchecked`),
  and only then does a different estimate, size or verdict refuse with `SearchChanged`;
  and the duplicate-operation check is made again (unless
  `--allow-concurrent`). A change refuses and nothing is sent.
- **Sending and after.** The one `POST`, then `ActionRun::after_send`: the operation from
  `Location` under section 4.4's rule (key or path form, the Graph origin, the case posted
  to and a valid operation id), the wait, and the operation check. An add's `Location` was
  on Graph's origin, in key form, under the case posted to (Observed, PR 10.0), so the
  operation read is the one the tool's own `POST` started (Derived). Its `reviewSet` and
  `search` read `null` while it runs, are absent once it finishes, and were refused with
  `400` with `$expand`, `$select` or a type-cast path (Observed, PR 10.0); so they cannot
  be read back through Graph v1.0 (Derived). The check
  is therefore the weaker one the maintainer chose on 15 December 2026 (section 12.6,
  question 8), to be refined after field use. The operation must:
  - have action `addToReviewSet` with add detail (`ediscoveryAddToReviewSetOperation`);
  - have `createdBy.user.id` equal to the signed-in account's object id (an add's
    `createdBy` carried an object id, Observed, PR 10.0);
  - have a `createdDateTime` no earlier than five minutes before the end of the recheck,
    the window `started_since` uses;
  - echo the `itemsToInclude` and `additionalDataOptions` sent, each compared as a set of
    the comma-separated values. A property absent or `null`, or a whole value that is
    empty, `none` or `0`, counts as the empty set, on either side; inside a list every
    member counts, so `messageConversationExpansion,none` is not
    `messageConversationExpansion` (PR 9.8 made this strict; before, the add check dropped
    `none` and `0` from a list too): an add sent with no `additionalDataOptions` echoed
    `"0"`, a string (Observed, PR 10.2), and `exportReport` echoed `additionalOptions:
    none` (Observed, PR 2.5). An add sent with `messageConversationExpansion` echoed it,
    and `itemsToInclude` echoed `searchHits` (Observed, PR 10.2);
  - and, when it carries a `reviewSet` or `search` with an id, carry the ids sent. A
    relationship that is `null` or absent is not a mismatch.

  Anything else is `UnexpectedLocation`, as in `after_send` today: exit 1, nothing
  fetched, and the error gives the `purview operation list <case>` command to find the
  operation by hand (section 4.4); no candidates are read. A verified result carries
  `relationships: "unread"` when either relationship could not be compared (Graph gave
  none, or gave an id that may be the one sent in another form, "As built (PR 10.3)"
  below), and its notes
  say in fixed text that Graph does not show which review set and search the operation
  used, so the tool relies on the `Location` header of its own request. A `Location` on
  another host, as a hold's was (Observed, PR 8.0a), is `UnexpectedLocation`, and the
  operation is never read through it.
- **Evidence.** `evidence_files` gains one rule: for action `addToReviewSet` with add
  detail, the files of `reportFileMetadata` that are not content parts
  (`is_content_part`); for any other action and detail pair, nothing, as today. A file is
  downloaded only through `DownloadClient` under section 4.7's host rule. An add's report
  file was named on a host that matches that rule (Observed, PR 10.0), so it is
  downloaded; a file on any other host is listed by `fileName` and `declaredSize` only.
  An add's `size` is not its file's length: in field use the file was about 5% of it,
  and the `size` about the search estimate's indexed size (about 1.0 times without Teams
  context, 1.07 times with it) (Observed, PR 10.2), so it is most likely the size of what
  was added (Derived). So an add's file takes `Content-Length` as its length (section
  4.7), and each file in the result carries Graph's figure as `declaredSize`, with a note
  that it is not the file's length; every other action's files are still compared with
  the `size` Graph gives. The add's report file was a zip by name
  (`Reports-…-AddToReview-….zip`, Observed, PR 10.2), and held Items, Locations, Settings
  and Summary files as an item report does, its items files having the item report's
  columns, `Item class` and an id column among them, but named `Items_1-<date>.csv`
  (and `Items_2-…`), not `Items_N_*.csv` (Observed, PR 10.2). The report reader takes
  both names, so `parse` reads the add's report when given its path, as a zip or a
  folder of its files. Without the comparison with Graph's `size`, the tool's download
  of both add report files passed the `Content-Length` check, the zip central-directory
  check and the size limits (Observed, PR 10.2). `collection` stays `unchecked`; no report parser is applied to these
  files. `operation get --check`
  uses the same rule, and `manifest.json` records the files with the operation's action,
  so that `parse`, `case record` and the PR 4.1 report lookup, whose rule names only
  `estimate`, `report` and `export`, never take one as a search's report: `parse` on a
  case id and an add's operation id stays `ReportNotDownloaded`.
- **Unclear outcome.** As for `report`, when the `POST` itself has no clear answer
  (`WriteOutcomeUnknown`): candidates by `createdBy` and time (`started_since`, from five
  minutes before the end of the recheck) over `addToReviewSet` operations, each read and
  marked by whether its options match the ones sent, and listed by operation id, status
  and creation date only, then exit 1. Candidates are only shown, never used. Graph
  accepts a second add to a set while one runs (Observed, PR 10.0), and the relationships
  cannot be read, so the error says in fixed text that the candidates cannot be told
  apart by review set or search. An add's `createdBy` carried an object id (Observed, PR
  10.0), unlike a hold's (Observed, PR 8.0a).
- **Stopped early.** Three stages, as `ActionRun` and `wait_for_active` tell them apart
  today (`commands/action.rs`). The first exists as it is; the second and third come from
  `operation::stopped`, whose output today gives the operation, its last status and the
  resume command but not what was sent. PR 10.2 (built) extends that output (`Applied::Produced`)
  with the review set id and the search id, which are validated ids and stay unwrapped as
  every other id does, and the `itemsToInclude` and `additionalDataOptions` sent, fixed
  values also unwrapped, and PR 10.3 with the `outputName`, under its key of
  `output::UNTRUSTED_KEYS` with `--wrap-untrusted` applied to that document:
  - While `--after-running` waits, before the plan: nothing was sent. The deadline exits 5
    and Ctrl-C 130, and the command is run again.
  - After the `POST`, before the operation finished (`--no-wait`, the `--wait-timeout`
    deadline with exit 5, Ctrl-C with exit 130): only the header was checked, so the
    result says the operation is `submitted` and not verified, with the operation id and
    what was sent (the review set id, the search id, and the `itemsToInclude` and
    `additionalDataOptions` sent), the earliest creation time the operation check accepts
    (five minutes before the end of the recheck), and nothing downloaded. `review-set
    export`'s submitted result gives that time too. It gives
    `purview operation get <case> <op> --wait --check` to resume.
  - During the download, after the operation was verified (Ctrl-C, exit 130): the result
    says it was verified, and some evidence files may already be in the data directory.
    It gives `purview operation get <case> <op> --check`, which downloads the rest into
    the default data directory, never into an `--out DIR` the command was given
    (`commands/operation.rs`), so after a run with `--out` it may download evidence a
    second time, there.
  `operation get --check` on an `addToReviewSet` operation shows its `reviewSet` and
  `search` ids when Graph gives them, else `null` with `relationships: "unread"`, and
  downloads the evidence files only after the action and detail agree; it never refuses
  an operation for an unreadable relationship. The `reviewSetId` and `searchId` keys it
  adds are the tool's own: Graph's answer for an add carries no keys of those names, nor
  `collection` (Observed, PR 10.2, from a trace). `--check` knows only the operation id, so
  it checks the action and detail alone; it does not know the recheck's time, the
  options or output name sent, or the ids sent. After the second stage the operator
  makes those checks: the operation id is the one the submitted result names (from the
  tool's own `Location`), and the operator compares the `createdBy`, `createdDateTime`,
  options and any relationship ids `--check` shows with the signed-in account and what
  the submitted result records as sent. The same holds for `review-set export`, whose submitted result adds
  the `outputName` sent (under its untrusted key) and whose `--check` shows the
  operation's `reviewSet` id (or `null`, as for an add) and `outputName`.

##### `purview review-set export <case> --review-set-id ID --name OUTPUT [--description TEXT] [--format msg|pst] [--after-running | --allow-concurrent] [--no-wait | [--wait-timeout DUR] [--poll-interval DUR]] [--no-download] [--out DIR] [--expect-digest HEX]` (write: action; built in PR 10.3)

`POST …/reviewSets/{set}/export` with `outputName`, `description` (holding
`naming.marker`), `exportOptions: "originalFiles"` and `exportStructure` from `--format`
(`msg` by default; `none` and the deprecated `directory` are never sent).

- **Preflight.** The case must be active (`CaseNotActive` otherwise); the review set is
  read by `--review-set-id`; active `contentExport` operations in the case block the plan
  (`ConcurrentOperation`), unless `--allow-concurrent`, and `--after-running` waits them
  out, as for an export. `--no-wait`, the timing flags, `--no-download`, `--out` and
  `--expect-digest` are `export create`'s, with `estimate`'s conflicts; `--strict` is not a
  flag until PR 10.0 shows a collection check. Any `addToReviewSet` operation in the case that has not finished
  also blocks the plan (`ReviewSetFilling`) when its `reviewSet` is this set or cannot be
  read, since the set's content is still changing; `--after-running` waits for it too,
  and `--allow-concurrent` does not override it. An add's `reviewSet` reads `null` while
  it runs (Observed, PR 10.0), so in practice any unfinished add in the case blocks the
  export (Derived).
- **Plan.** The case, the review set (id, name), the body, and what the set holds as far
  as it can be read. Graph documents no count of a review set's items, and an add's
  `reviewSet` and `search` cannot be read (Derived, PR 10.0), so the plan says in fixed
  text that neither the total nor the searches added are known, and lists the case's
  finished `addToReviewSet` operations by id, status and date for the operator to judge.
  The review set's name, any other export's
  `outputName` each sit in a JSON object under the same key of `output::UNTRUSTED_KEYS`,
  never in a plain string line, as for `review-set add`; the plan is not marked
  `WritePlan::with_own_text`. Effects: "Collects a copy of the items the review set holds when the export runs,
  with their content, into export packages."
- **Recheck.** After approval and before the request, the case (still active) and the
  review set (same id and name, else `ReviewSetChanged`) are read again, and the duplicate check and the check for
  unfinished adds are made again; a change refuses and nothing is sent.
- **The operation.** The header must pass section 4.4's rule; anything else is
  `UnexpectedLocation`: exit 1, nothing fetched, and the error gives the `purview
  operation list <case>` command (section 4.4); no candidates are read. Graph's example
  `Location` lies under `/v1.0/compliance/ediscovery/cases(…)/operations(…)` (Docs), but a
  review set's export answered with a `Location` on Graph's origin under
  `/v1.0/security/cases/`, in key form (Observed, PR 10.0), which section 4.4's rule
  accepts; the compliance form stays refused. The operation read must have action
  `contentExport` and export detail (`ediscoveryExportOperation`), `outputName` equal to
  the one sent, `createdBy.user.id` equal to the signed-in account's object id, and a
  `createdDateTime` in the window of `review-set add`. Its `reviewSet`, when it carries
  one with an id, must be the set's; one that is `null` or absent is not a mismatch, and
  the result carries `relationships: "unread"`, as for an add (section 12.6, question 8).
  Any mismatch is `UnexpectedLocation`, exit 1, nothing downloaded, as `after_send` treats
  an operation of another action today.
- **Unclear outcome.** When the `POST` has no clear answer (`WriteOutcomeUnknown`), the
  candidates are `contentExport` operations created since five minutes before the end of
  the recheck after approval (`started_since`, as `report` and `estimate` set the window),
  each read and marked as matching or not by the `outputName` sent, and by its `reviewSet`
  id when Graph gives one. As built, at most the first ten candidates are read
  (`RESOLVE_AT_MOST`); a later one, one whose read fails, and one whose record gives no
  `outputName` are marked "outputName not read", never as having another name.
  Each candidate is listed by operation id, status and creation date only; the error
  repeats neither `outputName` nor any other tenant text. Then exit 1. Candidates are
  only shown, never used; the operator checks one with `operation get`.
- **Stopped early.** The three stages of `review-set add`'s "Stopped early": nothing sent
  while `--after-running` waits; `submitted` and not verified, with the `outputName` sent,
  after the `POST` and before the operation finished; verified, with some files possibly
  downloaded, during the download.
- **Graph's message.** Dropped from every error of the export request, since it can echo
  the `outputName` or description sent, as for `review-set create` (above): a 4xx keeps
  its code and HTTP status with a fixed message, and a `WriteOutcomeUnknown` (section
  4.3's unclear outcomes) gets a fixed reason that speaks of the export.
- **Evidence and download.** `evidence_files` gains a second rule: for action
  `contentExport` with export detail, the summary and load files of `exportFileMetadata`,
  named by a pattern PR 10.0 records, and never a content part; for other pairs, nothing.
  Those files are downloaded first; content parts only when PR 10.0 has shown the layout
  and a count to compare them with, else exit 4 with `ItemsNotDownloaded` and the
  `download` command, as `--format pst` is report-only today. `operation get --check` and
  `manifest.json` follow the same rule as for adds. Whether `export index` and `export
  read` can read a review-set export (its load file, its folder structure, the `.msg`
  items) is PR 10.3's question, from PR 10.0's files.
- **As built (PR 10.3).** `src/commands/review_set_export.rs`, through `ActionRun` with
  `set_export`. Approval is `y` or `--yes`, as for `export create`: an export changes
  nothing in the review set. The body sends `exportOptions: "originalFiles"` alone; the two
  exports observed in PR 10.0 sent `originalFiles,fileInfo`, so that Graph accepts
  `originalFiles` alone, and echoes the `outputName` of a request that also carries a
  description, are Assumptions until the command's first live run. `--name` is checked as
  every name sent is (`sent_text`); Graph documents no length limit for `outputName`, and
  the tool sets none. The pattern of the summary and load files is the `Reports-` prefix
  (Observed, PR 10.0: one `Reports-…-StartReviewSetExport-….zip` per export), so the
  evidence rule and the download use `Keep::Reports`, as a search's export does. Every file
  beyond those is withheld, whatever its name: no count is known to compare the content
  with, so the run exits 4 with `ItemsNotDownloaded` and the `download` command whenever
  the export lists one and the run downloads; under `--no-download` nothing is withheld and
  no such reason is given. The result lists each file not downloaded by `fileName` and
  `size`, which for an export is the file's length (Observed, PR 10.0), with the status
  `notDownloaded`. No report parser is applied to the report files (`collection:
  "unchecked"`): their Summary names an export and no search (Observed, PR 10.0). The
  duplicate check, the unfinished-add check and `--after-running` read the case's operation
  list; an entry whose action cannot be read, or is none of the values Graph documents
  for another action (`OTHER_ACTIONS`, Docs; `unknownFutureValue` is not one of them),
  counts as both an export and an add, since neither can be ruled out. An add is listed as
  finished only with a status Graph documents as finished
  (`OperationStatus::is_known_finished`); one with a missing or unknown status is
  unfinished, and never listed as both. `--after-running` waits for exactly the entries the plan
  would block on (`wait_for_active_unless` with the plan's rule, `does_not_block`): every
  unfinished `contentExport`, every unfinished `addToReviewSet` not known to be to another
  review set, and every entry of a missing or undocumented action. An add known to be to
  another review set is neither waited for nor ends the wait. As for every command, it
  waits only for an entry with a usable id and a status read as not started or running
  (`Active::waitable`); any other entry blocks the plan at once, with the flag or without,
  and the refusal then advises `--after-running` only when every entry the wait examines,
  which are the entries that block, can be waited for (`Busy::waitable`), else `operation
  list`. Under `--allow-concurrent` the plan warns that the
  flag starts the export despite a possible duplicate only when no unfinished add blocks
  it. `operation get`'s human view shows an operation's creation time with its fraction of
  a second, when it has one, so that it can be compared with `earliestCreatedDateTime`. An id Graph gives for a review set is compared as an opaque id
  (`review_set_write::compare_id`, shared with `review-set add`), with three outcomes:
  the same (`routes::same_opaque_text`: equal exactly, or two hyphenated GUIDs equal
  ignoring ASCII case); maybe the same (not that, but the same GUID once both are parsed as
  one, such as 32 bare digits against the hyphenated form); or different. Each use fails
  closed on "maybe the same": an unfinished add that names such an id blocks the plan, the
  recheck and is waited for, as one whose review set cannot be read; the operation check
  takes it for no mismatch and reports `relationships: "unread"`, since the tool cannot say
  it is the set. "Maybe the same" covers only the forms a GUID parser reads and
  `ReviewSetId::parse` accepts: the 32 digits without hyphens, and the `urn:uuid:` form. A
  GUID in braces is not one of them: `ReviewSetId` refuses `{` and `}`, so the id is
  unusable, which the operation check takes for a mismatch (`UnexpectedLocation`) and the
  unfinished-add check for an add whose review set cannot be read (it blocks). The
  operation check tells a value that is present and differs
  (`NotVerified::Differs`, always `UnexpectedLocation`) from one the record does not carry
  (`Missing`). Only an absent or `null` value is missing: an `outputName` that is not a
  string, a `createdDateTime` that is not a time and a `createdBy` whose user id is not a
  string are present and differ. For an operation that ended `failed` or `submissionFailed`, missing values
  alone do not make it another operation: the command reports the failed operation (exit
  4, its status, `verified: false`, no file downloaded), so that the operator sees that it
  failed. The tool has not confirmed that this operation is the one the request started,
  so the exit-4 reason and the result's note (`failed_unverified`) say so, say that the
  request sent may still be running, and give the `operation list` command to read before
  sending again; the reason reaches stderr in the human view under `--no-download` too. On
  an operation of any other status a missing value is still `UnexpectedLocation`.
  `review-set add` follows the same rule for its creator, creation time and each of its
  two options on its own. An operation that the `Location` header names and that was
  already in the case's operation list as read after approval existed before the request,
  so it is `UnexpectedLocation` before any wait or read, under `--no-wait` too
  (`ActionRun::existed`, ids compared ignoring ASCII case); under `--allow-concurrent`
  `review-set add` reads no operation list after approval, so it keeps the ids of the list
  its plan read, and an operation created between the plan and the send is not covered
  then. A `reviewSet` (or, for an add, `search`) that is present and not an object, or
  whose `id` is present and not a string, is unusable as a braced GUID is: only an absent
  or `null` relationship or id is "not given". The progress line that ends the wait says
  that no operation the export waits for is unfinished, since an add to another review
  set may still run.
  `earliestCreatedDateTime` is the limit the check applies, with its fraction of a second,
  for `review-set add` too. Graph's message is dropped from a failed read of the operation
  list and from a
  read that ends the wait for the operation; a transient failure during that wait prints
  a warning without Graph's message (section 4.6), as for every command that waits
  (`src/poll.rs`). A stopped document is not a success envelope, so the command wraps the
  `outputName` under `sent` itself and adds `untrustedNotice`. `operation get` on a review
  set's export adds `reviewSetId`, `relationships` and `collection`, and `--check`
  downloads its `Reports-` files without reading them. Whether `export index` and `export
  read` read a review-set export is still Not checked: the content part of a `msg` export
  was not observed in PR 10.0 (`docs/api-notes.md`), so neither command is changed or
  claimed to read one.

##### Saved queries and tags (PR 10.4, in v1.0)

`review-set query create <case> --review-set-id ID --name NAME [query flags]` would `POST`
a saved query built by `src/kql`, and `review-set tag` would `POST applyTags` on one
query. The maintainer put both in v1.0 on 15 December 2026 (section 12.8); they are
designed here only far enough to keep the route list honest, and get a design of their
own after PR 10.3.

---

## 4. Architecture

### 4.1 Crate layout

```text
src/
  main.rs        tokio entry; calls cli::execute
  lib.rs
  cli.rs         Clap tree; execute() and #[doc(hidden)] execute_with(Env) -> Outcome
  env.rs         Env: endpoints, credential store, clock, stdin/stdout/stderr, terminal detection
  auth.rs        device code and PKCE login, refresh, id-token account claims
  token.rs       TokenProvider: lazy refresh for both resources, SecretString newtypes
  secrets.rs     CredentialStore trait and KeyringStore (from entra: Windows chunking and lock, macOS label)
  config.rs      config.json, data directory, atomic writes, 0600 and 0700 modes
  error.rs       PurviewError, typed predicates, metadata() for JSON codes
  origin.rs      Origin type, exact-origin checks, URL redaction for output
  graph.rs       GraphClient: the only Graph transport; GET, paging, send_write(ApprovedWrite)
  routes.rs      ReadRoute and WriteRoute enums: every method and path the tool may use
  poll.rs        operation polling state machine with a deadline
  commands/      bodies of the read commands (case.rs, search.rs, operation.rs, record.rs) and key
                 resolution (mod.rs); cli.rs checks arguments, signs in and dispatches;
                 directory.rs is the directory lookup behind --person (phase 7);
                 hold.rs is hold list and hold get (PR 8.1); hold_write.rs is hold
                 create and hold source add (PR 8.2); hold_release.rs is hold
                 release (PR 8.3)
                 review_set.rs is review-set list and review-set get (PR 10.1);
                 review_set_write.rs is review-set create and review-set add (PR
                 10.2); review_set_export.rs is review-set export (PR 10.3)
  sources.rs     a search's named sources: SiteUrl, the intended list in a description,
                 and its comparison with additionalSources (phase 7)
  holds.rs       a hold's intended list (HoldList), effective scope, source check and
                 effective state (PR 8.1)
  download.rs    DownloadClient: origin binding, streaming, temporary files, publishing, manifest
  trace.rs       TraceSink: redacted JSON exchange recording
  redact.rs      Redactor applied to every output sink
  model/
    wire.rs      tolerant records as Graph sends them, with the raw JSON kept
    valid.rs     validated inputs for commands (CaseRef, SearchForAction, DownloadableFile)
    requests.rs  request bodies
  kql/
    lexer.rs     tokens
    parser.rs    recursive-descent parser to a syntax tree (abstract syntax tree, AST)
    classify.rs  term and address classification
    guard.rs     narrowing verdict
    build.rs     builder used by the query flags
  naming.rs      template rendering
  safety.rs      WritePlan, approval, ApprovedWrite
  zipread.rs     zip opening, entry discovery, counting readers, limits
  report/
    csvread.rs   byte-order-mark handling, per-record byte budget, header index
    estimate.rs  Locations, Statistics
    summary.rs   header-less Summary and Settings parser
    items.rs     streaming Items_N reader, dedup aggregation, filters, JSONL
    profile.rs   counts, top-N lists, histograms, sender normalisation
  export/
    join.rs      Target path normalisation and join (phase 4)
    index.rs     export index (phase 4)
    read.rs      export read: parse pool, reorder buffer, records (phase 5)
    attachment.rs export attachment: one attachment of one .msg
    document.rs  export document: one document (PR 7.2)
    untrusted_file.rs origin marker and active kinds for a file written out (PR 7.2)
  msg/           phase 5
    cfbread.rs   compound file container access through the cfb crate
    props.rs     MAPI property streams and the fixed-size property table
    body.rs      HTML and text body selection, cleaning, quote cutting
  pst/           phase 9, designed (section 4.12): read-only Unicode PST reader (NDB, LTP,
                 messaging subset) with bounded walks and per-item budgets
  output.rs      table, plain, JSON envelope, sanitise, wrap-untrusted (from entra)
contrib/
  create-purview-app.sh   app registration; dry run by default, --apply to change (section 5.2)
  install.sh, resign.sh   from entra, identifier com.aberoham.purview
tests/
  scripts/msg-crosscheck.py  development only: uv script with extract-msg pinned (phase 5)
  scripts/pst-crosscheck.py  development only: uv script with libpff-python pinned (phase 9)
  generated.rs   ignored: writes the fixtures of both cross-checks and the release smoke test
  suite.rs       the integration tests' one program: lists the files below and the rest
  cli.rs         assert_cmd: offline process contracts only
  flows.rs       in-process flows through cli::execute_with against wiremock origins
  support/       origins, replay loader, zip and .msg generators, canary scanner
  fixtures/      section 8.3
```

### 4.2 Differences from `entra`

| Area | `entra` | `purview` |
|---|---|---|
| Write path | none; `--no-write` is nominal | nine Purview writes, each through a plan and approval checked at the transport (section 6.2) |
| Resources | Graph | Graph plus the Purview eDiscovery app, from one refresh token |
| Token use | the client holds an access token string | `TokenProvider`, refreshed lazily during long waits (section 4.5) |
| Account identity | `/me` (`User.Read`) | id-token claims; no `User.Read` grant, which the observed consent did not include |
| Account selection | `--account` is strict; some commands with an *implicit* account fall back to other stored accounts after a typed refusal | always one identity, explicit or default, with no fallback, because case visibility and the audit trail depend on it. `--account` matches the stored key or `upn`, without alias resolution |
| Redirects | disabled | disabled for Graph; only same-origin redirects on download (section 4.7) |
| Response bound | 8 MiB | 8 MiB for Graph JSON; downloads streamed under their own limits |
| POST retry | not applicable | never automatic (section 4.3) |
| Exit codes | 0, 1 | 0, 1, 3, 4, 5, 130 with per-code JSON shapes |
| Test harness | `with_base_url` on the client | `Env` injected into `execute_with`, for in-process flows |
| tokio features | `full` | `rt-multi-thread, macros, time, net, io-util, fs, signal, sync` |

### 4.3 Graph transport (`graph.rs`, `routes.rs`, `origin.rs`)

**Origins.** `Origin` is scheme, host and effective port. The Graph origin is
`https://graph.microsoft.com:443`, set in `Env`. `GraphClient` sends a request only when the
URL's origin equals the Graph origin exactly and its path lies below the base path `/v1.0/`.
That covers paging links and polling URLs as well as constructed routes. Redirects are disabled. User-controlled path segments are encoded
one at a time through `url::Url`.

**Routes.** Requests come only from `ReadRoute` and `WriteRoute`.

`WriteRoute`, with every POST the tool can send:

| Variant | Method and path |
|---|---|
| `CreateCase` | `POST /security/cases/ediscoveryCases` |
| `CloseCase(case)` | `POST /security/cases/ediscoveryCases/{case}/close` |
| `CreateSearch(case)` | `POST …/{case}/searches` |
| `EstimateStatistics(case, search)` | `POST …/{case}/searches/{search}/estimateStatistics` |
| `ExportReport(case, search)` | `POST …/{case}/searches/{search}/exportReport` |
| `ExportResult(case, search)` | `POST …/{case}/searches/{search}/exportResult` |
| `AddSource(case, search)` | `POST …/{case}/searches/{search}/additionalSources` |

`AddSource` answers with the created object; its observed status is 200 (Docs: 201). The
directory reads lie below `/v1.0/users`, outside the case routes: `ReadRoute::Users`
(filtered by `mail`) and `ReadRoute::User(DirectoryKey)` (one user by sign-in name or
object id; `DirectoryKey` is a full address or a GUID, one path segment). They need the
delegated permission `User.Read.All` (Docs; Observed). `ReadRoute::Groups` and
`ReadRoute::Group` read the groups collection by mail and a single group by id with
`GroupMember.Read.All` (Docs). No custodian or non-custodial route exists, and
no `PATCH` or `PUT`; the one `DELETE` is `ReleaseHold`. The hold routes are
`CreateHold` and `AddHoldUserSource` (PR 8.2, below), `ReleaseHold` (PR 8.3) and
the reads `LegalHolds`, `LegalHold` and `LegalHoldSources`.

`ReadRoute`: list and get cases, searches and operations; the search's `custodianSources`,
`noncustodialSources` and `additionalSources` (Docs, section 6.4); the search's
`lastEstimateStatisticsOperation` (Docs, section 6.9; from PR 2.4); and the case's
`custodians`, `noncustodialDataSources`, `legalHolds`, `legalHolds/{id}/userSources` and
`legalHolds/{id}/siteSources` (Docs). Every read route is `GET`.

`GraphClient` has two request methods: `get(ReadRoute)` (from PR 1.3) and
`send_write(ApprovedWrite)` (from PR 2.1, together with its argument type). A unit test
asserts that `WriteRoute::all()` equals the table above, with the hold and review-set
routes built so far. No `PATCH` or `PUT`
exists anywhere in the crate, and `DELETE` only in the production code of `src/routes.rs`
for `ReleaseHold`, with its one call in `send_write`; a test scans the source tree for
those method names.
Adding a write needs a reviewed design, a change to that test and an update to
`docs/safety.md`.

**Hold routes (phase 8; `CreateHold` and `AddHoldUserSource` built in PR 8.2).** Phase 8
adds four write routes and one read route, so `WriteRoute::all()` (below) gains four
variants: eleven if phase 8 ships before phase 10. PR 8.2's mailbox part adds the first two,
so `WriteRoute::all()` lists nine, and PR 8.3 adds `ReleaseHold`, so it lists ten;
`AddHoldSiteSource` is built with the site flags (the rest of PR 8.2), so with phase 10's
three it lists fourteen, thirteen of them `POST`s. Graph's answer to it is Docs only until PR
8.0b.

| Variant | Method and path | Graph answers (Docs) |
|---|---|---|
| `CreateHold(case)` | `POST …/{case}/legalHolds` | 201 and the policy |
| `AddHoldUserSource(case, hold)` | `POST …/{case}/legalHolds/{hold}/userSources` | 201 and the source |
| `AddHoldSiteSource(case, hold)` | `POST …/{case}/legalHolds/{hold}/siteSources` | 201 and the source |
| `ReleaseHold(case, hold)` | `DELETE …/{case}/legalHolds/{hold}`, no body | 204 |

`ReadRoute` has `LegalHold(case, hold)`, the `GET` of one policy (built in PR 8.1);
`LegalHolds` and `LegalHoldSources` existed already. `HoldId` stays an opaque string that addresses one path
segment, since the documented ids take two forms (Docs), tightened as section 3.5 says.
Because `HoldId` holds a `String`, `WriteRoute` loses `Copy` (it keeps `Clone`), and the
constant `WriteRoute::ALL` becomes `WriteRoute::all()`, built with a `HoldId::nil()` used
only to spell the routes; code that copies a route today clones it. `answers_with_object`
is true for the three `POST`s and `takes_body` false for `ReleaseHold`.

A phase 8 plan is built only from a typed request that fixes its route:
`WritePlan::create_hold(case, CreateHold, Vec<HoldSource>)` makes the series, and
`WritePlan::release_hold(case, HoldId, subject)` the release, computing its subject digest
(section 3.5), so a hold route can never be paired with another route's body and a
release plan never lacks its subject. A standalone `hold source add` is built by
`WritePlan::add_hold_source(case, HoldId, HoldSource)`, which picks `AddHoldUserSource` or
`AddHoldSiteSource` from the source's own type. The generic constructor, `WritePlan::new`,
refuses every hold route, so these three are the only ways to build one. The seven
routes before phase 8 keep today's constructor; the typed guarantee covers the phase 8 routes
only.

**Review-set routes (phase 10; the reads built in PR 10.1, `CreateReviewSet` and
`AddToReviewSet` in PR 10.2, `ExportReviewSet` in PR 10.3).** Phase 10 adds three write routes, then two more in PR 10.4,
all `POST`; and the reads `ReviewSets(case)`, `ReviewSet(case, set)` and
`ReviewSetQueries(case, set)`, built in PR 10.1. Each PR adds its routes to whatever
`WriteRoute::all()` holds when it lands: PR 10.2 made it twelve (eleven `POST`s and the
release), `AddHoldSiteSource` thirteen, PR 10.3 made it fourteen (thirteen `POST`s and the
release), and PR 10.4 makes it sixteen. `WritePlan::create_review_set` and
`WritePlan::add_to_review_set` build the two plans of PR 10.2 and
`WritePlan::export_review_set` the plan of PR 10.3, and `WritePlan::new` refuses every
review-set route. `ReleaseHold`, built in PR 8.3, stays the only `DELETE`.

| Variant | Method and path | Graph answers (Docs) |
|---|---|---|
| `CreateReviewSet(case)` | `POST …/{case}/reviewSets` | 201 and the review set |
| `AddToReviewSet(case, set)` | `POST …/{case}/reviewSets/{set}/addToReviewSet` | 202, operation in `Location` |
| `ExportReviewSet(case, set)` | `POST …/{case}/reviewSets/{set}/export` | 202, operation in `Location` |
| `CreateReviewSetQuery(case, set)` (PR 10.4) | `POST …/{case}/reviewSets/{set}/queries` | 201 and the query |
| `ApplyTags(case, set, query)` (PR 10.4) | `POST …/reviewSets/{set}/queries/{query}/applyTags` | 202 |

Each is built only from a typed request, as the hold routes are, and the generic
constructor refuses them. No route updates a review set or a query (those are `PATCH`es),
and none deletes a query.

`WriteRoute::method()` returns a `WriteMethod` enum, `Post` or `Delete`, and only the
`ReleaseHold` arm of its exhaustive `match` gives `Delete`; a unit test asserts that
`ReleaseHold` is the one variant of `WriteRoute::all()` with `Delete`. `send_write` chooses
reqwest's builder by a `match` on that enum, so the method is never chosen from text at run
time. No `PATCH` or `PUT` is added, and no other `DELETE`: no source removal, no case or
search delete.

`tests/write_allow_list.rs` changes in three ways, and stays otherwise as it is:

- `forbidden_words` keeps `PATCH` and `PUT` everywhere. The upper-case `DELETE` is allowed
  only in the production code of `src/routes.rs` (the part before its unit-test module, as
  `production_code` finds it), at most twice: the `ReleaseHold` doc comment and the
  `"DELETE"` string that `WriteMethod::as_str` returns for the plan and the `--verbose`
  line. Its unit tests build the word at run time from pieces, as `tests/write_allow_list.rs`
  does. It stays forbidden in every other file, and in that test module, in code, strings
  and comments.
- `forbidden_http_calls` keeps refusing `.delete(` in every file that talks HTTP, except one
  call inside `GraphClient::send_write` in `src/graph.rs`, found by the span rule that
  `misplaced_posts` uses for `.post(`; a second call there fails, as a second `.post(` does.
  The credential store's `.delete(` in files that do not use reqwest stays allowed.
- `forbidden_calls` and the rule that only `send_write` and the identity client build a
  `POST` are unchanged.

The test's own samples gain a `.delete(` outside `send_write`, a second one inside it, and
`DELETE` in a file other than `routes.rs`, each of which must be found. `docs/safety.md` and
`AGENTS.md` change with it (section 6.10).

**Retries.**

- **GET:** at most 3 attempts. Retries happen on connection errors, timeouts, a truncated
  body, 429, 500, 502, 503 and 504. `Retry-After` is honoured in seconds or HTTP-date form,
  up to 60 s; a longer one ends the GET with Graph's error rather than wait. Otherwise the wait is 250 ms × 2^(attempt−1), capped at 30 s. A 401 makes the token
  provider refresh once, then the GET is retried once, within the same three attempts.
- **POST: never retried automatically**, whatever the status or error. Only a 4xx other than
  408 and 429 is a clean refusal. A connection that could not be opened sent nothing and is
  `GraphUnreachable`. Every other answer is `WriteOutcomeUnknown`: none, a timeout, 408, 429,
  a 5xx, a redirect (never followed), and a 2xx whose body cannot be read, is not a JSON
  object, or is empty for a create, which Graph answers with the created object (Docs). A `Retry-After` header
  says when to try again; it does not prove the first request had no effect. If the outcome
  is unclear (timeout, reset, 5xx, 429), the command runs the reconciliation in section 6.7
  and exits 1 with `WriteOutcomeUnknown`. A 401 on a POST is reported and not retried. Before
  a POST, the provider refreshes the Graph token if fewer than 5 minutes remain, so a 401
  should not happen.
- No 429 has been observed (Observed). The retry path is tested with mocks only.

**Paging.** The tool follows `@odata.nextLink` only on the Graph origin, and only to the
collection's own path (compared ignoring ASCII case, apart from a hold or review set id
that is not a GUID, which must match exactly once percent-decoded since Graph may treat it
as case-sensitive (Assumption). Hold and review set ids seen in field use were GUIDs
(Observed, PR 8.0a and PR 10.0), and a GUID id is compared ignoring case, as a case id is,
since whether Graph keeps a GUID's letter case in a paging link is not known (Assumption).
That a link keeps the path's form, not an OData key form, is an Assumption). It stops on a
repeated link and after 200 pages. Paging has not been observed on cases or operations; it
is handled anyway. A list read by `case close` preflight, the hold list read to find a hold
(`hold get`'s lookup), or the review-set list read to find a review set (`review-set
get`'s lookup), must reach its final page, or the command fails; `hold get`'s own source
lists and `review-set get`'s saved queries warn and are left out when incomplete (section
3.5).

**Envelope.** `Page { value: Vec<serde_json::Value>, next_link: Option<String> }`. Each
element is parsed into a wire record separately, so one bad element cannot fail the list
(section 7.1).

### 4.4 Identifiers and the `Location` header

- `CaseId(Uuid)`, `SearchId(Uuid)`, `OperationId(String)` (validated as 32 hexadecimal
  characters).
- Every action returns 202 with a `Location` header naming the operation (Observed). Its
  form in the trace was
  `https://graph.microsoft.com/v1.0/security/cases/ediscoverycases('<case>')/operations('<op>')`
  (Observed (trace)). The parser accepts both that key form and the path form
  `…/ediscoveryCases/<case>/operations/<op>`, case-insensitively. It requires the Graph
  origin, the case id the tool posted to, and a valid operation id. Polling then uses the
  canonical route built from those ids. Anything else is `UnexpectedLocation` and stops the
  command. In that case the operation may still be running, so the error message shows the
  reconciliation command. There is no fallback to the raw URL. The header exists only on the
  original 202 response, so PR 2.3, the first PR that posts an action, checks the form live.

### 4.5 Tokens at runtime (`token.rs`)

```rust
pub struct SecretString(Box<str>); // Debug prints "[redacted]"; no Display; no Serialize except into the credential store

pub struct GraphToken(SecretString);
pub struct DownloadToken(SecretString);

#[async_trait]
pub trait TokenProvider: Send + Sync {
    async fn graph(&self, min_validity: Duration) -> Result<GraphToken>;
    async fn download(&self, min_validity: Duration) -> Result<DownloadToken>;
    async fn invalidate_graph(&self);
}
```

- `GraphClient` and `DownloadClient` hold an `Arc<dyn TokenProvider>`, never a token string.
- Before each request, `graph` refreshes when fewer than 60 s remain; before a POST, when
  fewer than 5 minutes remain. Refresh rotates the refresh token and stores the newest one.
  A refresh is written to the credential store before its tokens are used. If the store
  refuses the write, the refresh is that command's error, and the rotated refresh token is
  never used; the provider keeps the credential the store still holds.
- The Graph refresh request is built from the stored scope list: short Graph permission
  names get the `https://graph.microsoft.com/` prefix, repeats are dropped and
  `offline_access` is added when missing. A response whose Graph permission set (ignoring
  case, the resource prefix and the OpenID Connect entries) differs from the stored one is
  refused, and nothing is stored: the stored scope must describe the token in use, and a
  refresh must neither widen nor narrow a session. A response without a `scope` keeps the
  stored list.
- `download` runs only when a download starts, after polling ends, never at command start.
  It refreshes when fewer than 5 minutes remain, before each file. The server is assumed to
  check the token when a request starts, not during the transfer (Assumption; PR 4.1 checks
  this with a download that outlasts the token).
- A missing `download` entry in the stored credential triggers one silent refresh attempt.
  If the identity platform refuses it for want of consent (error code `65001`, matched as a
  complete code), the error is `DownloadNotConsented` with its remedy. Any other failure,
  such as a network error or an expired session, keeps its own error and remedy, and a
  later call may try again.
- A consent refusal, whether for a missing entry or while renewing an expired one, stops
  further download attempts in the process: the entry is cleared and the credential stored
  without it, so a later call finds no expired entry to renew and fails at once with
  `DownloadNotConsented`.
- Concurrent refreshes in one process share one refresh request, guarded by a
  `tokio::sync::Mutex` (tokio feature `sync`). Writes from several processes to the store
  follow `entra`'s locking.
- Every secret value the provider has held during the command, including superseded access
  tokens and refresh tokens after rotation, stays registered with the Redactor until the
  process exits (section 6.8).
- `TokenResponse` and `DeviceCodeResponse` hold their secret fields as `SecretString`, so a
  derived `Debug` cannot print them.

### 4.6 Polling (`poll.rs`)

States, from the Graph documentation for `caseOperationStatus`:

| Status | Meaning here | Evidence |
|---|---|---|
| `notStarted` | continue | Observed |
| `running` | continue | Observed |
| `succeeded` | stop, success | Observed |
| `partiallySucceeded`, `failed`, `submissionFailed` | stop, exit 4; `operation get` shows `resultInfo` in the record, and the reason gives only the status, code and subcode | Docs |
| `unknownFutureValue` or any other string | stop, exit 4, show the raw value in the record, not in the reason | Docs or Assumption |

- **Deadline.** `--wait-timeout` is a single deadline. It covers sleeps, `Retry-After` waits
  and requests in flight: each read runs under `tokio::time::timeout` for the time left, and
  each sleep is cut to the time left. When it passes, the command exits 5 without a further
  read.
- **Each read** is checked: a record without a valid id or status, or for another
  operation, ends the command. A read that ends after the deadline does not count, even if it
  shows the operation finished; the command exits 5 with that status.
- **Failed reads.** A read that gets no complete response, or 429 or any 5xx, once
  `GraphClient` has made whatever attempts it makes (section 4.3), does not end the wait. A
  warning goes to stderr with the code, the HTTP status and any `Retry-After`, never Graph's
  message, which can repeat sent or tenant text; when no status came back, it says why in
  the tool's own words. That includes a
  `Retry-After` longer than the 60 seconds `GraphClient` waits for: the poll
  waits the interval or the `Retry-After`, whichever is longer, cut to the deadline. Any
  other failure, including a token that cannot be had, ends the command.
- **Interval schedule:** 10 s for the first 2 minutes, then 30 s up to 10 minutes, then
  60 s. `--poll-interval` overrides it.
- **Observed timings,** from the queries sampled in one tenant:
  - estimates took about 5 minutes, for queries of one to ten terms;
  - small item reports took 2 to 4 minutes, and one took 18;
  - one large item report took about 50 minutes;
  - one export with its downloads took about 10 minutes.

  That most of the large report's time was spent queued is Derived from its zip entry times.
  Other queries and tenants may differ. The default deadline of 2 hours leaves room above
  these.
- `percentProgress` is displayed but treated as a hint only. The trace showed only 0 and 100
  (Observed (trace)).
- `completedDateTime` of `0001-01-01T00:00:00Z` on a running operation reads as `None`
  (Observed).
- **Not-found grace.** Only for an operation the same command has just submitted: a 404 in
  the first 30 s is retried (Assumption: possible delay before the operation is visible).
  `operation get --wait` fails on a 404 at once.
- **Progress** goes to stderr when stderr is a terminal and `--verbose` is off:
  `estimate 3f2a…: running · 4m10s`.
- **Ctrl-C** (tokio `signal`, injected through `Env` as `Interrupt`) ends the wait, prints the
  resume commands available in the running release (section 3.3) and exits 130. One listener
  covers the whole wait, and a read in flight is abandoned. The service carries on running the
  operation. A case-close wait prints `purview case get <case>` instead.

### 4.7 Download (`download.rs`)

**Which URL may receive the token.** The `downloadUrl` from operation metadata must:
- use `https`, have no user information, and use port 443 (explicit or implied);
- have a host matching `^[a-z0-9-]+\.proxyservice\.ediscovery\.svc\.cloud\.microsoft$`
  (case-insensitive, no trailing dot).

The observed host was `eur.proxyservice.ediscovery.svc.cloud.microsoft` (Observed); `eur` is
read as the tenant's region (Derived). Other regions are assumed to share the suffix
(Assumption).

The `DownloadToken` is bound to that one origin. It is sent only to a request whose origin
is identical, never to another host under the same suffix. Tests override the pattern only
through `Env`.

**Headers.** `Authorization: Bearer <download token>` and `X-AllowWithAADToken: true`
(Observed: 200). A Graph token gets 401 (Observed). The two token types are distinct, so a
Graph token cannot be given to the download client by mistake. A 401 or 403 is
`DownloadRefused`, and its remedy names `eDiscovery.Download.Read` and `auth refresh`.
A 400 on a file of an item report or an export created at least two weeks before (or of
unknown age) is `DownloadLinkExpired`: such files have been refused with 400 two to three
weeks after the operation (Observed; the cut-off is Derived), so its message says the link
has probably expired and names `purview report` or `purview export create`. A 400 on any
other file, a newer report's or export's included, and on the download that follows a
submission in the same run, is `DownloadBadRequest`; files younger than two weeks downloaded,
so the advice starts there (Derived). Both keep the status 400, and the `report`
and `export create` plans say to download within about two weeks (`docs/api-notes.md`,
#115).

**Redirects.** These are handled by the tool, not by `reqwest`:
- A redirect to the same origin is followed, at most 3 times, with the same headers.
- A redirect to any other origin is refused with `CrossOriginRedirect`. It is not followed
  with or without credentials, so no plaintext, private-address or storage-signature target
  is ever contacted.
- The notes say the prototype followed redirects without inspecting them, so whether any
  occur is unknown (Observed: "redirects followed; none observed needed checking"). PR 1.5
  makes a live download with redirects disabled and records the result. If the proxy turns
  out to redirect to a storage host, a separate design is needed: credentials stripped, the
  signature query never logged.

**Timeouts.** The download `reqwest::Client` has no total `.timeout()`. It has
`.connect_timeout(30 s)` and `.read_timeout(120 s)`, which reqwest resets after each read, as
the idle timeout. It does not decompress (`no_gzip`), so the size and SHA-256 are those of
the bytes the service sent.

**Writing a file.**
1. Sanitise the server file name (section 4.7.1) and check for collisions within the
   operation.
2. If the target exists and the manifest shows it verified (same size and SHA-256), report
   it as already downloaded and stop for this file. If it exists otherwise and `--overwrite`
   is not given, refuse before making any request. A target that is a symlink is refused in
   every case.
3. Create a temporary file `.<name>.<random>.part` in the target directory with
   `create_new`, mode 0600. Write to it with `tokio::fs`.
4. Stream into it, computing SHA-256. Abort when the byte count passes the known `size`, or,
   when `size` is unknown, passes `download.max_unknown_size` (default 1 GiB; estimate report
   files had `size: 0`, Observed, and were well under a megabyte). Every download also obeys
   `download.max_size` (default 64 GiB). An add to a review set's `size` is not its file's
   length (Observed, PR 10.2; section 3.5, "Review-set commands"), so its file's known size
   is `Content-Length`, or, without one, it counts as of unknown size; the `size` Graph
   gave is reported as `declaredSize`.
5. Check the length against `size` when known, and against `Content-Length` when present.
6. Run `sync_all` (on a blocking thread).
7. Open the zip's central directory from the temporary file. Every file the service offers
   is a zip (Observed), so a file that is not one is refused.
8. Only after steps 4 to 7 pass, publish it under the final name.
   - **Default, no replace:** `std::fs::hard_link(temp, final)`, which fails atomically with
     `AlreadyExists` if another process created the name in the meantime. Then the temporary
     file is removed. On `AlreadyExists` the command refuses with `TargetAppeared` and keeps
     the other process's file. A filesystem without hard links gives `PublishUnsupported`,
     naming `--overwrite` as the alternative.
   - **With `--overwrite`:** `std::fs::rename`, which replaces the old file on every
     platform. The manifest is first written without every entry that reaches the target
     (section 3.5); the replacement's entry is added after the rename (step 9).
9. Update `manifest.json` atomically (temporary file and rename) after publication. Each
   entry records:
   - case id, operation id and action;
   - server file name and local file name;
   - size and SHA-256;
   - `downloadedAt`.

   An entry recorded for a file that was already present and matched a fresh download
   (Recovery, below) also has `recovered: true` and `compared: true`, and its
   `downloadedAt` is when it was recorded. The guard verdict
   of an estimate, and its `--allow-generic` reason when the query needed the override,
   are in its plan only; the manifest does not record them.

**Failures.**
- Before publication, the temporary file is removed and the final name is left untouched.
- By default, if publication succeeded but the manifest update failed, the verified file
  stays. The command exits 1 with `ManifestWriteFailed`, naming the file by its position
  among the files to download. `TargetExists`, `TargetAppeared`, `PublishUnsupported` and
  the refusal of a link at a target name the file the same way, or not at all, never by
  its local name, which is made from the tenant's.
- With `--overwrite`, a manifest update that fails before the rename replaces nothing. A
  rename that fails leaves the old file with no entry, so the next run compares it with a
  fresh download and refuses it with `TargetExists` unless the two match. A manifest
  update that fails after the rename is `ManifestWriteFailed`, as by default.
- **Recovery:** the next `download` or `--check` in that directory finds, under the local
  names of the operation's files, files that no entry it can trust reaches (no entry, or
  one of this file that is of another action, of a length other than Graph's current
  `size`, or an uncompared recovery). A file over the limit its download would have
  (`download.max_size` for an add's file, else the cap of step 4), of a length other than
  Graph's `size` when Graph gives one, or whose central directory does not open is
  `TargetExists` with no request. Every other one is downloaded again into a temporary
  file, under the usual checks of steps 3 to 7, and the file found is recorded, with
  `recovered: true` and `compared: true`, only when the two have the same length and
  SHA-256; otherwise the command refuses with `TargetExists`, and `--overwrite` replaces
  the file with the new download. This relies on a second download giving the same bytes:
  Observed for an estimate's and an add's report file (`docs/api-notes.md`, "Downloading a
  file twice"); Not checked for an export's parts and an item report's file, for which a
  difference would make recovery refuse. The temporary file is
  removed either way, and the file found is never replaced without `--overwrite`. This
  holds for every action, adds included: local checks alone would let an unrelated zip of
  the same name and length, or any zip when the length is unknown, be recorded as the
  server's file, and an export's `ItemsGate` would then trust its row counts. A comparison
  that refuses also drops every entry that reached the file, so no reader takes it for
  this file. A comparison whose download the server refuses with a 4xx other than 401 and
  403, such as the 400 of a link that has expired two to three weeks after the operation
  (Observed, `docs/api-notes.md`), cannot check the file: it is kept, every entry that
  reached it is dropped, the other files are still compared and downloaded, and the
  command exits 4 with a reason that names the file by its position and carries the
  refusal's code (`DownloadLinkExpired`, `DownloadBadRequest` or `CommandFailed`). This
  matters after an upgrade, when an uncompared recovery an earlier release wrote meets an
  operation whose links have expired. 401 and 403 refuse the download token, which every
  file shares, and stay the command's error. `ItemsGate` counts the report parts by path, then reads each part's length
  and SHA-256 again and treats the count as unknown when any part differs from what its
  download or comparison verified. The actions and `operation get --check` likewise read
  a report as evidence only when, after it is read, it still has the length and SHA-256
  verified (`Done::unchanged`); otherwise the collection is unchecked with the reason "a
  report part changed after it was verified". `report --profile` checks the same after
  profiling the report and gives `ProfileUnavailable` with that reason when it changed. A run keeps one Ctrl-C listener across its
  fetches and the count between them, polled once as soon as it is made (as `download`
  and `operation get --check` also do), so a Ctrl-C
  after the report part is published, or during the count of a report part reused from
  an earlier run, stops `export create` with exit 130 before any items part is requested.
  A Ctrl-C while planning reads a reused file stops the run before the next file is
  planned or any request is made, so a later file's planning refusal cannot hide it, and one
  after the last poll, such as while every file is reused, still exits 130. A swap of a file
  and its restoration between the read and the hash is not detected: it needs a
  concurrent writer inside the operator's own data directory during the run. `parse` and `case record`, finding a report through the
  manifest, skip a `recovered` entry without `compared: true` and say so: the check
  (`operation get --check` or `download`) needs the operation's download links to be live,
  and a zip path given directly is read as given.
- **Status.** Only `200` is a whole file. The tool never asks for a range, so any other
  success, a `206 Partial Content` included, whose `Content-Length` describes a part, is
  refused.

#### 4.7.1 File names

Server file names embed the case, search and export names (Observed), so they can be long
and contain any character. The tool:

- splits the name into stem and extension (`.zip` is kept);
- replaces `/ \ < > : " | ? *`, control characters and leading or trailing dots and spaces
  with `_`;
- prefixes `_` to Windows reserved names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`,
  `LPT1`–`LPT9`);
- cuts the stem, on a character boundary, so the whole name fits 200 bytes, and adds `~` plus
  8 hexadecimal characters of the SHA-256 of the original name when it cuts;
- checks that the result is a single normal path component;
- when two files of one operation map to the same name, without regard to case, adds the
  hash suffix to both, and does the same for `manifest.json`; a name that is still not
  unique leaves that file out (`FileNotDownloadable`). Names that differ only in Unicode
  normalisation are not detected; on a file system that treats them as one, the second
  publication fails with `TargetAppeared` and nothing is replaced.

The manifest keeps the original server name, because `export index` matches item zips by
that name.

### 4.8 Zip and comma-separated values (CSV) parsing (`zipread.rs`, `report/`, `export/join.rs`)

**Zip limits.** The byte limits are counted on bytes actually read, through counting `Read`
adapters; the entry count is checked against the zip's declared count first, and a `.msg`
whose declared size is over its limit is refused before it is read. The ratio uses the
declared compressed size, capped at the zip's length up to its end record, and is checked only past 1 MiB of
output:

| Limit | Report and estimate zips | Export items zips |
|---|---|---|
| Entries | 1,000 | 1,000,000 |
| Decompressed bytes per entry | 4 GiB | `--max-entry-bytes`, default 64 MiB |
| Decompressed bytes, total | 64 GiB | unbounded; each entry is read and dropped |
| Compression ratio per entry, checked during reading | 1,000 | 1,000 |

The `parse` commands, `export index`, `operation get --check`, and `estimate`,
`report` and `export create` when they download, read
`limits.report_zip_entries` and `limits.csv_max_record_bytes` from config; only
`export index` reads `limits.export_zip_entries`. `download`, `export read`, its
`--report` included, and `export attachment` use the built-in limits. `--max-entry-bytes` sets the per-entry limit of an items zip; the other
byte limits and the ratio are fixed in the code. In the observed tenant, a large item report was tens
of megabytes compressed and about eleven times larger uncompressed (Observed). An item
export with several thousand items stayed far below the export entry limit (Observed).

Entry names must pass `zip`'s `enclosed_name()`. A name that fails is `HostileZip`. Entries
are never extracted to disk, with two exceptions. `export attachment` and `export document`
(PR 7.2) each write one thing the person names into `--out`: an attachment's data, or one
document entry's bytes, read under the per-entry limit and the ratio, and written to a
file named from the entry, never from the zip's or the tenant's names (section 4.11). The
second, a temporary file for a deflated `.pst`, was designed and is not built (section 4.12,
"Status"). Report
zips are recognised by `Locations-*.csv`,
`Statistics-*.csv`, `Summary-*.csv`, `Settings-*.csv` and `Items_(\d+)[_-].*\.csv` (the `-`
form an add to a review set's report uses, Observed, PR 10.2). Items files are read in
numeric order of N; two of one N are refused. A large report was split into several items files of about
200 MB each (Observed). Zip64 and the compression methods used by real exports are recorded
in PR 4.1 (one small export: items stored, report deflated, Zip64 end records, and 296
bytes after the items part's end record; `docs/api-notes.md`); the `zip` crate's `deflate`
feature is enabled from PR 1.5, and `deflate64` only if an export needs it.

**A downloaded report by case and operation.** Every `parse` command takes `<case> <op>`
in place of `<zip>` (#51; two values, Abe's decision of 2 December 2026, so that the form
is told by the number of arguments and never by what a value looks like). Both are ids, as
`operation get` reads them: the command is local, and a case name cannot be looked up
without signing in, so a first value that is not a case id is refused. The report is read
from `<data root>/cases/<case>/<op>/`, the directory `download` and the actions write to
(`defaults.data_dir`, else the platform's). Its `manifest.json` names the files, and the
report is an entry of that case and operation that may be the action's evidence by the
rule of `evidence_files` (section 3.5): for an entry whose action is `export`, a file the
service named `Reports-…`; for `estimate` or `report`, a file that is not an items part;
for any other action, none. The file must be a regular file of that directory, not a
link, of the size the manifest records. Of several such files the first, in the
manifest's order, that reads as a report zip with the action's evidence is the report,
as `operation get --check` chooses it. Nothing is created. The data root is used as
given, as `download` uses it; below it, a directory or file that is a link is refused.
No such file, a file whose size differs when no other is the report, several candidates
of which none reads as a report, a linked directory, or a manifest that is a link, too
large, not a manifest or of another version is `ReportNotDownloaded`, whose message never
repeats an id or names a path; a manifest that the system will not open is the I/O error
it is. When the report is missing or changed, the message names `purview operation get
<case> <op> --check`, which downloads the report alone; `download --overwrite` would
fetch an export's items parts too. When the only files downloaded are of an add to a
review set or of a review set's export, it says to give a file's path. The other refusals say what is wrong with the
directory, or to give the path of the file to read. The manifest has no record of the operation's detail,
so the lookup goes by the recorded action alone. The file's SHA-256 is not checked again;
`operation get --check` does that. An entry marked `recovered: true` without
`compared: true`, which an earlier release recorded without checking the file against the
server (section 4.7, "Recovery"), is never the report: when no other entry is, the
command refuses with `ReportNotDownloaded` naming `purview operation get <case> <op>
--check`, which compares the file with a fresh download and records it again. `case
record` reads the report this way, so such an operation is unmatched with its local
report `unusable` and that command as `checkCommand`. `export index`, `export read`,
`export attachment` and `export document` do not take an items part's name from such an
entry either: the zip's own file name is its part name, with a warning on stderr, as for
an entry of another size. Such an entry, like one of another size, still ties the zip to
its case and operation, so a part of PST files of that operation beside it still refuses
the zip (`PstPart`).

**Several reports as one set.** `parse items` and `parse profile` take `--also <ZIP>`, any
number of times: each names another item report of the case (a zip or a folder, by path
only), read after the first in the order given, and all are de-duplicated together with
the key above (#75). An item in more than one report is one unique item, whose `copies`
and `locations` count across the set; the records keep their shape. `--max-unique` and the
filters apply to the set, and the report limits to each report. `--all-rows` writes every
row of each report as it is read, so when a later report fails in JSON Lines mode, the
rows of the earlier ones are already written and the exit is 1; under `--json` nothing
but the error document is written. The stderr summary says how many reports were
read, when more than one, and, except under `--all-rows`, gives the unique items by key
kind (`unique items by key: N by Internet
message ID, N by Immutable ID, N by a hash of their fields`), so that a reader sees how
much of a count rests on the weaker keys. A report that cannot be read, or that is not an item
report, is named by its `--also`'s position, never by its path. The same report given
twice is counted twice. Whether the key keeps apart copies that are one
message across reports is not settled (Observed in field use: a pooled count by this key
was well above a content-based count on one case and close to it on another).

**Report folders.** The `parse` commands also read a folder that holds the files of an
unzipped report, because reports downloaded from the portal are often unzipped at once
(Observed, #74). No other command reads a folder. The limits of a report zip bound the
read, as far as they apply to files that are not compressed:

- the folder may hold at most `limits.report_zip_entries` entries of any kind, counted
  while the listing is read, before any file is opened;
- a file gives at most the per-entry byte limit and all files together at most the total,
  both counted on bytes read;
- the record budget below applies unchanged;
- the ratio does not apply, as nothing is decompressed.

Only the folder's own regular files are read, by the same name rules as a zip's entries.
A subfolder is not entered. No link is followed: a path given that is a link to a folder
refuses the read, and an entry that is a link (on Windows, any reparse point) or another
kind of file is skipped, unless its name is a report file's, which refuses the folder. A
file is opened only while it is still the regular file the listing showed; on Unix the
file opened must have the listed file's device and inode, and on Windows, where the
standard library gives no such identity, its length and modification time. A refusal is
`ReportFolderRefused`, whose message never names a file; a folder without the files a
command needs is `NotAReportZip`, as a zip is. The output is that of the zip of the same
files; only messages say `folder` for `zip`. For that to hold when a report has two files
of one kind (a warning), the first by name is the one read, from a zip as from a folder;
before this, a zip's first in its own order was read.

**CSV.** The tool uses `csv` with `flexible(true)` and reads `ByteRecord`s as a stream.

- Files are UTF-8 with a byte-order mark (BOM) (Observed). A leading U+FEFF is removed from
  the first field of the first record explicitly.
- `RecordBudgetReader` wraps the input and fails with `RecordTooLarge` when more than
  `limits.csv_max_record_bytes` (default 64 MiB) is read between two record boundaries. The parser
  resets it after each record. Rust's `csv` has no field size limit of its own; the
  prototype's Python reader needed one raised.
- Headers are indexed by name. A missing column is a named warning, not a failure.

Settled in PR 2.3: the ratio is checked once an entry has given 1 MiB, so that a small,
very repetitive file is not refused; the entry cap is `limits.report_zip_entries`; a zip
that is not a zip, has too many entries or a name that leaves its folder, or passes a
limit, is `HostileZip`, whose message never names an entry. The column names, read by
name, are those of the notes: `Locations-*.csv` `DataSourceName`, `DataSourceType`,
`Location`, `LocationId`, `LocationType`, `LocationSubType`, `Count`, `Size`, `Status`,
`ErrorWarning`, `Query`; `Statistics-*.csv` `DataSourceName`, `DataSourceType`, `Location`,
`LocationType`, `LocationSubType`, `StatType`, `StatName`, `OriginalStatName`, `Value`
(Observed). The collection check is `unchecked` when the file it reads, or its `Location`,
`Status` or `StatType` column, is missing, when a row lacks the location, status or
`StatType` it needs, or when the zip holds more than one Locations or Statistics file. The
entry count declared by the end of central directory record (or its ZIP64 form) is read
before the zip is indexed, and an index with fewer entries than declared (a name listed
twice) is `HostileZip`. The ratio's compressed size is at most the file's size. The record
budget is checked on each record's own bytes; the reader below allows two 64 KiB buffers
more as a backstop.

**Summary and Settings.** These are parsed as before:

- `Summary-*.csv` has no header. It is key, value, description rows, with blank lines
  between groups (Observed). It is read whole, up to `limits.csv_max_record_bytes`, and
  split at blank lines outside quoted fields (settled in PR 2.3: the `csv` crate skips blank
  lines and its line numbers do not show them). Item-report summaries add a help link, `Export Name`, an item
  count table, an "Informational" table and a "Consumption summary" (Observed). The parser
  returns groups and a map of known keys.
- `StartTime (UTC)` uses the format `03/14/2026 9:07:41 AM` (an invented example; format Observed). It is parsed with
  `%m/%d/%Y %-I:%M:%S %p`; if parsing fails, the raw string is kept.
- `Settings-*.csv` has the header `"Setting Name","Value","Description"`, and some rows have
  two fields (Observed).

**Locations and Statistics.** Columns and meanings as in the notes (Observed, and again by
the PR 2.3 live check, which also saw Summary's `LocationCount` equal the number of
Locations rows):

- `Locations-*.csv` has one row per location searched. `LocationSubType` is one of
  `PrimaryMailBox`, `ArchiveMailBox`, `SystemMailbox`. `Status` is `Succeeded` or `Failed`.
  `Query` repeats the KQL on every row.
- In `Statistics-*.csv`, a row with `StatType: Error` names a failed location, with the
  message in `StatName`.
- Failed locations are the union of the two, keyed by `Location` and `LocationSubType`. A
  tenant-wide estimate in the observed tenant covered on the order of ten thousand locations,
  and a handful failed with a transient cancellation error (Observed).

**Items and deduplication.** An item report has one row per copy of an item in each mailbox;
it has 162 columns and no body text (Observed). In the observed tenant, a large report held
about 37 rows per estimated item, and about 12.6 rows per unique item (Observed, one
report).

- **Key:** `Internet message ID` if it is not empty, else `Immutable ID`, else a SHA-256 of
  `Item class`, `Date`, `Sender`, `Subject/Title` and `Conversation name`. Hash keys are
  counted and reported. Settled in PR 3.1: the hash is over the five fields, trimmed, as a
  compact JSON array of strings (an empty field as `""`), so that a `|` or any other text
  inside a field cannot make two items one; the key is the hash in lowercase hex.
- **Aggregation:** `HashMap<(KeyKind, Box<str>), UniqueAgg>` (keyed by kind and key, settled in
  PR 3.1). Each `UniqueAgg` holds the slim fields of
  the first row, a copy count, and a sorted `Vec<u32>` of interned `Location ID` indexes,
  deduplicated at the end. `parse items` writes its JSONL after the pass. Memory grows with
  the number of unique items, roughly 1 KB each (Assumption). `--max-unique` (default
  2,000,000) fails with `TooManyUnique` instead of exhausting memory. `--all-rows` keeps no
  map and streams.
- `Subject/Title` is empty for Teams messages; `Conversation name` labels them (Observed).
  `Date` uses the format `2024-06-03 08:15:00Z` (an invented example; format Observed).

**Profile:**
- unique items by `Item class`;
- top senders, after normalisation;
- top Teams conversation names;
- a histogram by day, week or month in UTC;
- counts by `Workload`;
- copies per item, mean and maximum.

Senders are lowercased. The forms `addr` and `Name <addr>` are accepted. A Teams thread id
(`19:…@thread.v2`) counts as "Teams thread" and never as a person (Observed: `Sender` is
sometimes a thread id). A `Sender` holding a list of addresses separated by `;`, cut at 255
characters, counts as an address list and never as a person (Observed on Teams file items,
`IPM.File.TeamsConversation`). Domains are mapped through `identity.domain_aliases`.
`--merge-local-part` merges local parts only within `identity.internal_domains`. The same
person was seen under an old and a new domain (Observed); merging across outside domains
would join unrelated people.

**Export join (phase 4).** The export's report CSV has one row per exported file, with no
copy per mailbox, and every row had `Status: Successful` in the observed run (Observed).

1. `Target path` has the form `Items.1.001.<export name>.zip\Exchange\Items\<id>.msg`
   (Observed). `normalise_target_path` splits off the first component (the part name, matched
   against the original server names of the given items zips) and turns `\` into `/`.
2. Items zips hold one flat folder, `Exchange/Items/<32 hex>.msg`, plus two directory entries
   (Observed in the prototype; the PR 4.1 export had none, Observed). With friendly names they
   keep their folder path (Observed). Section 3.5 (`export index`) says which entries are items
   and documents, and what becomes of the rest.
3. Every row matched exactly one file in the observed run (Observed).

The join is a `HashMap` from (part, entry) to the row. A repeated `Target path` keeps the
first row and is counted. A row for a part that was not supplied counts as `partMissing`.
An entry with no row has `joined: false`.

### 4.9 Trace (`trace.rs`)

`--trace DIR` writes one file per exchange:
`<unix-nanos>-<METHOD>-<last path segment, 40 chars>.json`, sanitised to `[A-Za-z0-9._-]`.
The format is the prototype's:

```json
{"time": "...", "request": {"method": "POST", "url": "...", "body": {...}},
 "response": {"status": 202, "headers": {...}, "body": {...}}}
```

- Request headers are never written.
- Of response headers, only these are kept: `content-type`, `content-length`, `location`,
  `retry-after`, `request-id`, `client-request-id`, `date`, `x-ms-ags-diagnostic`.
- Every URL, including `location` values and `downloadUrl` fields inside bodies, passes
  through `redact::url`. That function keeps only these query keys: `$top`, `$select`,
  `$filter`, `$expand`, `$skiptoken`, `downloadType`. Every other value becomes `REDACTED`,
  which covers storage signatures (`sig`, `se`, `sp`, `sv`) and any `code` or `token`.
- Token endpoint exchanges are never traced.
- Download responses record status, the kept headers and the byte count, never the body.
- So do directory reads (`/v1.0/users…` and `/v1.0/groups…`, the paths on which
  `redact::url` withholds the filter, a user's address and every group key; a user's object
  id is kept), at every status. A read's records can hold identifying
  information such as `mail`, `userPrincipalName`, `mySite` or a group's `id` (Derived, from
  the `$select` of each read), and a failed read's error text can quote the filter or the key
  (Assumption). The request side keeps none of it: a GET has no body, its URL and the file
  name pass through `redact::url`, which on a directory read also withholds `$filter` and
  `$skiptoken` (a paging link's skip token could encode the filter, Assumption), and a
  request that got no response records fixed text.
- Directories are created 0700 and files 0600.
- At start the tool warns: `warning: trace files hold tenant data (names, addresses,
  queries, case names); keep DIR out of version control`. If `DIR` is inside a git work tree,
  it warns again.
- At the end of a run that opened a trace, whatever its outcome and under `--json` too,
  one line on stderr gives the number of exchanges recorded and the directory, so the
  operator knows what to remove: `trace: N exchanges recorded in DIR, one file each`, with
  `; M could not be written` when a file could not be; the tool then tries to remove
  such a file, so that none is left incomplete. A command that opens no trace (a local one, or one that fails before
  sign-in) prints no such line. One estimate wrote about fifty
  files in field use (Observed, #65).

Traces exist to learn response shapes. They never become fixtures (section 8.1).

### 4.10 Output (`output.rs`)

Copied from `entra`:
- the table, `--plain` and JSON envelope;
- `sanitize` and `sanitize_multiline` on every string sent to a terminal;
- `--wrap-untrusted`, which covers case and search names and descriptions, subjects,
  conversation names, sender names, attachment names and bodies.

Every sink (stdout, stderr, trace, manifest) writes through the `Redactor` (section 6.8).

### 4.11 Reading exported items (phase 5: `export/read.rs`, `msg/`)

**Pipeline.**
1. One reader thread walks the items zip in central-directory order.
2. It reads each `.msg` entry into a `Vec<u8>`, up to `--max-entry-bytes`. `cfb` needs
   `Seek`, and zip entries do not provide it.
3. **The window.** Before reading an entry, the reader takes one permit from a counting
   semaphore of `W = 2 × jobs` permits. The output thread returns the permit only when it
   has written that item in order. At most `W` items are therefore anywhere between
   admission and output: raw bytes, being parsed, or waiting in the reorder buffer. One slow
   item early in the zip stops admission rather than letting later results pile up.
4. It sends `(index, bytes)` into a `crossbeam` channel; the permits bound it.
5. `--jobs` worker threads, run under `std::thread::scope` and not on tokio, parse each item.
6. Results go to an output thread (the command's own thread) with a reorder buffer, which
   writes in zip order. The buffer holds at most `W` entries.
7. `--thread-dedup` runs on the output thread after reordering, so output is the same for
   every `--jobs` value. Under it the pipeline runs twice: the first pass writes nothing and
   counts the repeats, and the second writes each kept record with its `copies`.

**Peak memory** is about `W × (max-entry-bytes + parsed item)` for the window, plus the CSV
join map. A transcript, at most 8 MiB of HTML, is split into its messages before they are
admitted, so one file's messages are held beside the window. The join map is roughly 1 KB per report row (Assumption), held for the whole run.
Every run without `--dedup` also keeps two 32-byte digests for each distinct message it has
seen, for the summary's count of repeats; with it, section 4.13 says what is kept. Under either flag the first pass holds its own copy of the
join map, so the peak is two of them, and one count for each message that has copies.
An entry over the cap gets
`error: "entryTooLarge"` without parsing.

**Record:**

```json
{"entry":"Exchange/Items/0123456789abcdef0123456789abcdef.msg","part":"Items.1.001.export_2026_03_14_0930Z.zip",
 "kind":"message","joined":true,"class":"IPM.Note","date":"2025-03-02T09:14:00Z","workload":"Exchange",
 "conversationName":null,"immutableId":"…","internetMessageId":"<…@contoso.example>",
 "subject":"Orders API cut-over",
 "from":{"name":"Alex Example","address":"alex@contoso.example"},
 "sender":{"name":"Alex Example","address":"alex@contoso.example"},
 "to":[{"name":"Sam Example","address":"sam@contoso.example"}],"cc":[],
 "sent":"2025-03-02T09:13:58Z","received":"2025-03-02T09:14:00Z",
 "attachments":[{"name":"plan.xlsx","size":48211,"contentType":"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet","embedded":false}],
 "headers":null,"body":"…","bodySource":"html","bodyTruncated":false,"quotedCut":true,
 "localMatch":null,"matchedTerms":null,"matchedFields":null,"weakFields":null,
 "matchCategory":null,"nearMatched":null,"error":null}
```

`date`, `workload`, `conversationName`, `immutableId`, `locationId`, `exportStatus` and
`exportError` come from the CSV; the other fields, `class` included, come from the `.msg` (decided for PR 5.2b:
the `.msg`'s class is kept so that adding `--report` changes no field already written). Without `--report` the seven CSV fields are `null` and `sent` and `received`, the message's own times, are the only times; the stderr summary says so, because a reader of a field test's output could not tell which field held the time (Observed, #57). `error` is one of `cfbInvalid`, `rtfOnly`, `attachmentOnly`, `emptyBody`, `noBody`,
`bodyDecode`, `entryTooLarge`, `entryUnreadable`, `unsupportedClass`, with `errorDetail`
explaining. Each attachment in `attachments` has `name`, `size`, `contentType`
(`PidTagAttachMimeTag`, as the sender's client declared it), `embedded` (an embedded
message, `PidTagAttachMethod` 5) and `message`, that message as section 4.13 gives it, else `null`.

**Parser choice.**

1. **Chosen: the `cfb` crate plus a reader of our own for the MAPI (Messaging Application
   Programming Interface) properties we need.** `cfb` reads the Compound File Binary
   container that `.msg` uses and is widely depended on. The engineer records the pinned
   version and its last release date in PR 5.1. The `.msg` property layout (MS-OXMSG) is
   published, so a small reader can be tested property by property:
   - Variable-length properties live in streams named `__substg1.0_<PPPP><TTTT>`. `PPPP` is
     the property id. `TTTT` is the type: `001F` is a UTF-16LE string, `001E` an 8-bit
     string, `0102` binary.
   - Fixed-size properties live in `__properties_version1.0`. Its header is 32 bytes for the
     top-level message, 24 for an embedded message, and 8 for an attachment or a recipient
     (Docs: MS-OXMSG 2.4.1; Observed: attachment sizes read only with 8). Each
     entry is 16 bytes, and type `0040` is a FILETIME.
   - Recipients and attachments are the storages `__recip_version1.0_#XXXXXXXX` and
     `__attach_version1.0_#XXXXXXXX`.

   Properties read:
   - **Message:** `PidTagMessageClass` 0x001A, `PidTagSubject` 0x0037,
     `PidTagConversationTopic` 0x0070, `PidTagInternetMessageId` 0x1035,
     `PidTagTransportMessageHeaders` 0x007D, `PidTagClientSubmitTime` 0x0039,
     `PidTagMessageDeliveryTime` 0x0E06, `PidTagInternetCodepage` 0x3FDE.
   - **From:** `PidTagSentRepresentingName` 0x0042, then
     `PidTagSentRepresentingSmtpAddress` 0x5D02 or `PidTagSentRepresentingEmailAddress`
     0x0065; the sender when the item has none of them.
   - **Sender:** `PidTagSenderName` 0x0C1A, then `PidTagSenderSmtpAddress` 0x5D01 or
     `PidTagSenderEmailAddress` 0x0C1F.
   - **Body:** `PidTagBody` 0x1000, `PidTagHtml` 0x1013, `PidTagRtfCompressed` 0x1009.
   - **Recipients:** `PidTagRecipientType` 0x0C15, `PidTagDisplayName` 0x3001,
     `PidTagSmtpAddress` 0x39FE, then `PidTagEmailAddress` 0x3003.
   - **Attachments:** `PidTagAttachLongFilename` 0x3707, then `PidTagAttachFilename` 0x3704,
     `PidTagAttachSize` 0x0E20 (else the data stream's length), `PidTagAttachMimeTag` 0x370E
     and `PidTagAttachMethod` 0x3705. `export read` reads no attachment's content;
     `export attachment` reads one, `PidTagAttachDataBinary` 0x3701.

   Unknown properties are ignored.
2. **Not used: `msg_parser`.** We need to read `PidTagHtml` as binary with its code page,
   because mail bodies are often only HTML (Observed). We have not confirmed that
   `msg_parser` exposes this. A wrapper we cannot extend would lose most mail text. It is
   also not added as a dev-dependency; the cross-check is against `extract-msg`.
3. **Cross-check, for development only: `tests/scripts/msg-crosscheck.py`.** The shipped
   binary is Rust only and never needs Python; a user of `purview` is not expected to have
   it. A contributor is expected to have Python with `uv`. The script is a `uv` script with
   `extract-msg` pinned that reads the same inputs and writes the fields the comparison
   needs. In the observed run, `extract-msg` read every item except the Teams system
   messages, all from the zip in memory (Observed). From PR 5.3, CI compares the two readers
   on generated items; on a private export a maintainer compares them by hand, reporting
   only counts.

**Body selection.**
1. `PidTagHtml`: a binary value is decoded with `PidTagInternetCodepage` through
   `encoding_rs` (default UTF-8); a string value is UTF-16LE. The text is then cleaned:
   - remove `<head>`, `<style>` and `<script>`; Office conditional comments
     (`<!--[if …]>…<![endif]-->`) are HTML comments, which the parser drops;
   - remove leftover style text matching `v\:* {behavior:…}`, as the VML (Vector Markup
     Language) text naive tag-stripping leaves behind (Observed). The similar `o\:*`,
     `w\:*` and `.shape` rules are removed too (Assumption: same origin);
   - convert with `html2text` at a width larger than the HTML, so nothing wraps;
   - set `bodySource: "html"`.
2. Else `PidTagBody`, with `bodySource: "text"`.
3. Else `PidTagRtfCompressed`, which is read only when neither of the others holds text
   (Observed: messages attached to mail in real exports, whose RTF was made from HTML). It is
   decompressed (MS-OXRTFCP), its size and checksum checked, to at most 64 MiB. RTF made
   from HTML (`\fromhtml`, MS-OXRTFEX) gives that HTML, which is then a body as in 1, with
   `bodySource: "html"`; any other gives its text, with `bodySource: "rtf"`: hidden text is
   kept, and pictures, embedded objects and the document's tables of fonts and styles are left
   out. The targets of its links are read for matching, as those of HTML are. RTF that cannot
   be read is `error: "rtfOnly"`. The reader is our own (`src/msg/rtf.rs`).

   HTML is bounded when it is converted, since the parser's time and the converter's output can
   grow with the square of what a sender nests: quotes, lists and headings more than 64 deep
   become plain blocks, and so do the cells of a table whose rows and columns need more than
   4 million widths between them. Formatting tags are dropped when a count of the tags shows
   more than 64 open at once. HTML in which the count shows more than 8,192 elements open, or
   that takes the parser more than 30 seconds, is `bodyDecode` unless there is plain text. The
   count is an estimate made before parsing; no HTML of the exports read comes near it.
4. Else, when the item has an attachment: `error: "attachmentOnly"`. In the v0.5.0 field
   test such items were Teams posts of a screenshot or an attached text file, and the
   search's terms were inside them (Observed), so Purview's index reads text in images and
   files (Derived) and such an item may be the hit.
5. Else, when an HTML or plain-text body exists but holds no text: `error: "emptyBody"`
   (Observed: a 136-byte HTML body in the same export).
6. Else `error: "noBody"`.

Settled in the unread-items PR (backlog item F29): the stderr summary lists the items with
an error, up to 20 by their place in their part, and by entry when it has the 32-digit form
(a friendly name is a person's text), with their error, attachment count, class and date,
then a count of the rest; it names no attachment, and offers `export attachment` when one
of them has an attachment.

#### `purview export attachment <items.zip> --entry <entry> [--item <item>] [--index N] --out <dir>` (local)

Writes one attachment of one `.msg` into `--out`, an existing directory that is not a link
(on Windows, not a reparse point), with no sign-in. `--entry` is matched exactly, as given and with no white space
trimmed, against the zip's entry names, and `--index` is the attachment's place in the record's `attachments`,
from 0, needed when there is more than one; `2.1` is attachment 1 of the message attached at
2 (section 4.13). An item of a `.pst` is named by `--entry` and `--item` (section 4.12). The entry is read under the limits of `export
read`, `--max-entry-bytes` included. Every kind of attachment is written, as the `.msg`
holds it, with no refusal by kind; an attached message, which `export read` reads, and an attachment with no data are
refused, since neither is a file. The maintainer's decision of 15 December 2026:
`export attachment` behaves as `export document` does, writing every kind and warning
about the kinds worth a second look, so that a Word or Excel attachment, or a program an
outside sender attached, can be looked at too. The attachment's name never makes the file
name: the file is `<entry stem>-attachment-<index>` and an extension, the stem the
entry's 32 hexadecimal digits, or `item-` and 32 of its SHA-256 when it has a friendly name. The extension is that of a kind
recognised from the leading bytes when there is one (PNG, JPEG, GIF, BMP with a known
header size, WebP, TIFF, PDF, and UTF-8 text with no control character but tab, line feed,
carriage return and form feed), so that other text, script source among it (a `#!` line
included), is written as `.txt`; else the last extension of the attachment's name, as the
sender gave it, when it is 1 to 16 ASCII letters and digits (the rule `export document`
applies to an entry), with a warning that it may not match the content; else none, with
`extensionKept: false` and a warning. The fourteen kinds a folder view acts on merely by
showing them, `.lnk`, `.pif`, `.url`, `.website`, `.scf`, `.desktop`, `.webloc`, `.inetloc`, `.library-ms`,
`.searchConnector-ms`, `.search-ms`, `.theme`, `.themepack` and `.deskthemepack` (`untrusted_file::acts_when_shown_in_folder`, compared in any case
after trailing dots and white space are removed), are written with no extension, the
bytes unchanged, with `extensionKept: false`, `activeKind: true` and a fixed warning that
names the kind only as a shortcut, a theme or a search or library description, in place
of the narrow rule's warning: the maintainer's decision of 15 December 2026, since Windows
Explorer resolves a `.lnk`'s or `.pif`'s icon path, or the icon file a `.url`, `.website`
or `.scf` names, when a folder merely shows it, and reads the wallpaper and brand image
paths of a `.theme`, `.themepack` or `.deskthemepack` to draw its thumbnail (Docs:
CVE-2024-21320 and CVE-2024-38030), which can send an authentication attempt to another
computer with no click (Assumption for all but the themes), Finder treats `.webloc` and `.inetloc` the same way (Assumption),
and the origin marker does not stop it. The check applies to the extension the name would
give and, when no extension is written, to the name's own last extension; a kind
recognised from the bytes keeps its extension, so a text `.url` is still written as
`.txt`. No other part of the attachment's name is used. The
file is created new with mode 0600 on Unix and, on Windows, with the permissions `--out`
gives it (no ACL is set, as for `config.json`, so the directory should be private), an
existing file is never replaced, and it is then marked as downloaded from elsewhere as
`export document` marks a file (`export::untrusted_file::mark_origin`); a marker that cannot
be set is a warning and `originMark.set: false`, and the file is kept. The result gives
`entry`, `item` (`null` for a `.msg`), `index` (a number, or the path as text, such as `"2.1"`),
`attachmentName` and `declaredType` (both wrapped by `--wrap-untrusted`),
`type` (the kind recognised, `null` when none was), `size`, `sha256`, `path` (which can
end in the extension the sender gave, such as `.exe`),
`extensionKept` (whether the file has an extension), `originMark`, `activeKind`,
`caution`, `warnings` and, for a PDF, `activeContent`; nothing of the content is printed.
No kind is safe to open as such (an image or text can carry a parser exploit, a PDF
script and embedded files, an Office file macros), so `caution`, also a `warning:` line on
stderr, says to look at the file raw first and to open it only with macros and scripts
off, and names the kinds that act when shown or opened, as for `export document`.
`activeKind` is true, with a fixed warning, when the extension written or the last
extension of the attachment's own name (lower-cased, after trailing dots and white space,
which Windows drops, are removed; the written extension is taken from the name as given,
so `setup.exe. ` is written with none and still flagged) is one of them
(`untrusted_file::acts_when_shown`), or when `declaredType`, in any case and without its
parameters, is one of `application/x-msdownload`, `application/x-msdos-program`,
`application/x-ms-shortcut`, `application/x-ms-installer`, `application/x-msi`,
`application/hta`, `application/x-sh`, `application/javascript`, `text/javascript`,
`application/x-python-code` and `application/vnd.ms-excel.addin.macroEnabled.12`
(`untrusted_file::type_acts_when_opened`; a nameless program declared as one is flagged):
a `.url` whose bytes are text is written as `.txt`
and still flagged, and a binary `.lnk` or a `.library-ms` is written with no extension and
flagged. Warnings are
fixed text and never repeat the attachment's name, extension or declared type.
`activeContent` lists the PDF names `/JavaScript`, `/JS`, `/OpenAction`,
`/AA`, `/Launch`, `/EmbeddedFile` and `/EmbeddedFiles` found in the uncompressed bytes; a
marker inside a compressed object stream is not seen, so an empty list proves nothing.
Abe's decision of 29 November 2026: tell the reader to be careful with every type and to
read it raw first, rather than refuse PDF. Messages never repeat `--entry` or `--index`.

#### `purview export document <items.zip> --entry <entry> --out <dir>` (local; PR 7.2)

Writes one document of an export's items zip into `--out`, an existing directory that is
not a link (on Windows, not a reparse point), with no sign-in; named by the maintainer on
15 December 2026 (section 12.8). `--entry` must be a document entry (section 3.5, `export
index`, "Settled in PR 7.2"), else it is refused before the zip is opened; the zip is
then opened as `export attachment` opens it, a part of a PST export that does not hold the
entry refused with `PstPart` (its items part holds documents, PR 9.9), and the entry matched exactly, as given and with no
white space trimmed. On Windows a zip holding an entry whose name ends in a dot or a space
is refused whole with `HostileZip` before any entry is read, since the zip reader's
`enclosed_name` refuses such a name there (Observed in CI); the rule is unchanged and
applies to every local command that opens the zip. It is read under
`--max-entry-bytes`, default 64 MiB, and held in memory; a larger one is `entryTooLarge`,
with a hint to raise the flag. Its bytes are written as the export holds them: documents
are Office files, PDFs, archives and whatever else a OneDrive holds, so no kind is
refused, as for `export attachment`. The file is `<32 hex digits>.<extension>` from the
entry, or `document-<32 hex digits>.<extension>` from the SHA-256 of an entry with a friendly
name, when the extension is 1 to 16 ASCII letters and digits, else the same name without one, with `extensionKept: false` and a warning; never the document's `File
name`. An entry whose last extension, in any case and after trailing dots and white space
are removed, is one of the fourteen kinds a folder view acts on merely by showing them
(as for `export attachment`: `.lnk`, `.pif`, `.url`, `.website`, `.scf`, `.desktop`, `.webloc`, `.inetloc`, `.library-ms`,
`.searchConnector-ms`, `.search-ms`, `.theme`, `.themepack` and `.deskthemepack`) is written without its extension, its bytes
unchanged, with `extensionKept: false`, `activeKind: true` and the same fixed warning in
place of the narrow rule's. It is created new with mode 0600 on Unix and, on Windows, with the permissions
`--out` gives it, as for `export attachment`, and an existing file is never replaced. It
is then marked as downloaded from elsewhere (`export::untrusted_file::mark_origin`): on
Windows a `Zone.Identifier` alternate data stream, `[ZoneTransfer]` and `ZoneId=3`, which
Office Protected View, macro blocking and SmartScreen read (Assumption); on macOS the
`com.apple.quarantine` extended attribute, `0081;<hex seconds>;purview;`, which
Gatekeeper and Launch Services read (Assumption); on Linux nothing. A marker that cannot be
set is a warning and `originMark.set: false` with the error's kind; the file is kept.
The result gives `entry` (wrapped by `--wrap-untrusted`), `size`, `sha256`, `path`,
`extensionKept`, `originMark` (`null` on Linux, else `name`, `set` and on a failure
`error`), `activeKind`, `caution`, `warnings` and, when the bytes start `%PDF-`,
`activeContent` as for `export attachment`; nothing of the content is printed.
`caution`, also a `warning:` line on stderr, says to look at the file raw first and to
open it only with macros and scripts off, and names the kinds that act when a file
browser merely shows them or when they are opened (`.url`, `.lnk`, `.scf`,
`.library-ms`, `.searchConnector-ms`, `.hta`, `.js`, scripts such as `.ps1`, `.psm1`,
`.psd1`, `.sh`, `.bash`, `.zsh`, `.command`, `.tool`, `.py`, `.pyw`, `.pl` and `.rb`,
programs, installers (`.msi`, `.msp`, `.mst`, `.cab`, `.diagcab`), disk images, registry
and remote desktop files (`.reg`, `.rdp`), Office files that can hold macros, the legacy
`.doc`, `.dot`, `.xls`, `.xlt`, `.ppt`, `.pot`, `.pps` and `.pub` and the Access
`.mdb`, `.mde`, `.accdb` and `.accde` among them, and web pages, help files, OneNote
files, Office add-ins and web queries: `.html`, `.htm`, `.mht`, `.mhtml`, `.xhtml`,
`.svg`, `.chm`, `.one`,
`.onepkg`, `.xll`, `.xla`, `.xlam`, `.wll`, `.ppa`, `.ppam`, `.xlsb` and `.iqy`).
`activeKind` is true, with a fixed warning, when the entry's
last extension, after trailing dots and white space are removed, is one of them
(`untrusted_file::acts_when_shown`). The list, the marker
and the caution are in one module, which `export attachment` shares. Whether `sha256`
equals the row's `Native SHA 256` has not been observed. Messages never repeat `--entry`.

**Documents.** An export holds documents from OneDrive and SharePoint in their own
format beside the `.msg` items (Observed, PR 7.0). `export index` and `export read`
list them by their entry and report row, and read nothing of them; `export document`
writes one out. Reading their text is a later item.

`IPM.SkypeTeams.SystemMessage` items failed in `extract-msg` (Observed). Here they produce
whatever properties can be read, with `error: "unsupportedClass"` when they have no body.

**Reading threads.** Quoted reply history repeats in every message of a thread (Observed).
- `--cut-quoted` cuts at the first line matching `^From: .+`,
  `^-----\s*Original Message\s*-----`, `^On .+ wrote:$` or `^_{32}$`.
- `--thread-dedup` keys on (`conversationName`, or the normalised subject; date; sender), as
  the notes suggest.

**Marking local matches.** `--match` and `--match-query` (`export/hits.rs`) mark whether an
item's own text holds a term. A local match is evidence; a local miss is not evidence that
Purview did not match the item, since Purview's index also reads attachments and text in
images (Derived from F29 of the field test: the search terms were inside a PNG screenshot
and an attached text file of items the export returned, Observed, though in an export with
Teams context that alone does not show they were hits) and, Assumption, metadata the item
does not show.
- **Terms.** A term is a word, a phrase, or either ending in `*`, which makes its last word
  a prefix. From `--match-query`, the words, phrases and `subject:` values that are under
  an even number of `NOT`s, in the order the query writes them; restrictions are not
  terms. Each operand of a `NEAR(n=N)` pair is a term, and a miss is decided as for the
  `AND` of the two; the distance is not measured (`--near` measures one). Terms that fold to the same words are one, shown as first given, `--match`
  first.
- **Words.** Text and terms are decomposed (Unicode NFD), then folded as the guard folds
  words (lower case, every combining mark removed in any script, final sigma read as
  sigma, ligatures split, and `ł`, `đ`, `ħ` and `ı`, which NFD leaves whole, read as `l`,
  `d`, `h` and `i`), so a precomposed letter and the letter with its combining mark read
  the same; then split at every character that is not a letter or a digit, so
  `orders-api` and `brindlewick.example` are phrases of two words.
  A phrase matches the same words in a row; a word matches a whole word. Assumption:
  Purview's keyword matching is by whole words, case-insensitive and not stemmed, with
  language-dependent word breaking that this does not copy. If Purview stems, a word it
  matched by its stem is `notMatched` here, the unsafe direction. Text without spaces
  between words, such as Japanese, is one word here.
- **Fields.** Each is matched on its own, so a phrase never runs from one into the next:
  the subject, the conversation topic, the text body before `--cut-quoted` and
  `--max-body-chars` cut it and before its URLs lose their queries, the `href` targets of
  the HTML body outside comments, with character references and percent escapes decoded
  (its text never shows them; an attribute value that reads `href=…` is taken too, which
  can only add a match), each attachment's name, each sender's and
  recipient's name and address, and, with `--report`, the row's `Subject/Title`, `Sender`
  and `Conversation name`.
- **The mark.** `localMatch` is `matched` when any term is found, with `matchedTerms` the
  terms found, also when the item has an error (which still counts for exit 4). Otherwise
  `matchedTerms` is `[]` and `localMatch` is `unchecked` when no text was read (an error,
  a record that could not be parsed, or a text body that could not be read), when the item
  has an attached file, or an attached message has one or was not read (no file is read,
  and an image's name says nothing of its content: Teams inline images have no extension,
  Observed), or when the query could match an item
  holding none of its terms (an OR branch with no term, such as `orders-api OR
  participants:…`, or a negated word on its own; NOT swaps AND and OR, as the guard's
  `every_match` does). With `--report`, a row whose `Has attachment` is `True` counts as
  an attachment, though the `.msg` holds none. Otherwise it is `notMatched`.
- Matching runs in the parse workers, on each item alone, so the output is the same for
  every `--jobs`. Each body stream is read from the container once and reused, so that
  matching never spends the read budget of twice the item's size. Words are read one at
  a time, keeping only as many as the longest term has, so a body costs one folded copy.
  With `--near`, a body that holds a term is folded once more and kept as a list of its
  words, with four flags per word, while its distance is measured.
  The text read for matching is dropped before the record leaves the worker.
- A record replaced because it held a secret (`redactionFailed`) keeps `entry`, `part`,
  `localMatch`, `matchedTerms`, `matchedFields`, `weakFields`, `matchCategory` and
  `nearMatched` (`null` without a
  match option), and `attachmentsMissing`, which changes the
  shape PR 5.1 settled; if that record still holds a secret, it is `{"error":
  "redactionFailed"}` alone, as before. A record for an item that could not be parsed
  has `localMatch` `unchecked` and `matchedTerms` `[]` on a matching run.
- The text body is read only when a body made from it may be wanted: always under
  `--body text`, under `--body html` when the HTML is only white space, and under either
  of the others with a match option. A text stream that cannot be read fails the item as
  `cfbInvalid`, so with a match option an item whose text stream is damaged fails under
  `--body none` and `--body html` too, where without one it does not (open item). Link
  targets decode every named character reference of HTML's table (`&eacute;`), through
  `markup5ever`, which `html2text` already uses.

**Counting by field.** Beside the mark, each item gets `matchedFields`, the fields a term
was found in, always listed in this order:
- `body`: the text body as the record writes it before `--max-body-chars`, so cut at the
  first quoted-reply marker under `--cut-quoted`, and the HTML body's link targets when
  no cut was made. A cut body leaves the link targets out, because a target's place
  before or after the cut is not known; this keeps `addressOnly` from being smaller than
  the cut implies.
- `subject`: the subject, the conversation topic, and with `--report` the row's
  `Subject/Title` and `Conversation name` (a Teams chat's name).
- `from`: the `from` and `sender` mailboxes' names and addresses, and the row's `Sender`.
- `to`, `cc`, `bcc`: each recipient's name and address.
- `attachmentNames`: each attachment's name.
- `attachedMessage`: any of these in a message attached to the item, at any level.
- `reactions`: the names and addresses of those who reacted to a message of a transcript. It
  is an address field, as `from` and the three after it are.

`--match-weak` terms are matched in the same fields into `weakFields`. Each record counted
gets one category, the first of these that fits:
1. `bodyMatched`: a term is in `body`.
2. `subjectOnly`: a term is in `subject` or `attachmentNames`.
3. `attachedOnly`: a term is in an attached message, at any level (section 4.13).
4. `weakOnly`: a weak term is in `body`, `subject`, `attachmentNames` or an attached message.
5. `unchecked`: no text body was read (an error, a record that could not be parsed, or a
   text body that could not be read, of the item or of a message attached to it), or either has an attachment that is not an
   attached message (`embedded: false`), or the `.msg` lists no attachment while, with
   `--report`, its row's `Has attachment` is `True`, the attachment's kind unknown. The
   `.msg` is the primary evidence: a row's `Has attachment` does not make an item that
   lists only attached messages `unchecked`. A match in an address field alone does not
   show what such an attachment says. An attached message read whole, with no file attached
   to it, does not make a record `unchecked`.
6. `addressOnly`: a term is in `from`, `to`, `cc`, `bcc` or a transcript's `reactions` alone.
7. `quotedOnly`: a term was found only in text `body` leaves out, the item's or an attached
   message's, which is the quoted history `--cut-quoted` removed or the link targets of a body it cut. Without the cut it
   does not occur. It outranks a weak term in an address field.
8. `weakOnly`: no term was found anywhere, and a weak term is in an address field. A weak
   term beside a term in the address fields changes nothing: a forename is in the display
   name of most mail to or from the person.
9. `unchecked`: nothing was found and `localMatch` is `unchecked`: the query could match an
   item that holds none of its terms.
10. `notMatched`.

Each category is split by whether a term is in `from` (weak terms do not count), so that
mail the person sent can be set aside. With `--cut-quoted`, a reply whose quoted history
names the person and whose addresses hold them is `addressOnly`, so that count is an upper
bound; without it, any quoted message naming them makes the reply `bodyMatched`, so the
count is a lower bound (Derived). Either bound holds only for the terms given, the
quote markers the cut recognises and the text read: quoted history in a style the cut
does not recognise stays in `body` under the cut, and a
form of the name not searched for, strong or weak, is not seen. `addressOnlyBound` says
which of the two the count is, within those limits. Run both to bound the answer. The
categories are computed in the parse workers with the mark, on each item alone, so they
are the same for every `--jobs`. Each record's `matchCategory` is the category it is
counted under, so the records of a category can be selected without repeating these
rules: an address match whose `.msg` lists no attachment and whose row says it has one
is `unchecked`, though its fields are those of an `addressOnly` record. The stderr
summary lists the categories in the order `bodyMatched`, `subjectOnly`, `attachedOnly`, `weakOnly`,
`addressOnly`, `quotedOnly`, `unchecked`, `notMatched`, which is not the order above.
`matchSummary.categories` is a JSON object with one key per category; the order of its
keys is not promised.

**Measuring proximity.** With `--near` and `--within N`, each record whose text body was
read gets `nearMatched`: `true` when its `body` field, as `matchedFields` reads it (cut
under `--cut-quoted`, with the link targets when no cut was made), holds an occurrence of
a term, from `--match` or the words and phrases of `--match-query`, and an occurrence of a
`--near` term with at most `N` words strictly between them, in either order; otherwise
`false`. Adjacent occurrences have none between them, so `--within 1` allows one word.
The words are those the matcher reads: the text folded and split at every character
that is not a letter or a digit, so `Pat's` is two words. A phrase occupies all its words
and a prefix (`word*`) the one word it begins; the two occurrences must not share a word,
so `--match "orders api" --near api` needs another `api`. Each string of `body` is
measured on its own, so a pair never runs from the text into a link target. Weak terms
take no part. This is the tool's own definition of near; it is not Purview's
`NEAR(n=N)`, which Graph accepts in a named search's query (Observed) and whose way of
counting words is Not checked (section 6.3). Like the categories, `nearMatched` is
computed in the parse worker on each item alone, so it is the same for every `--jobs`.
A record with no text body read has `nearMatched` `null`: what its text says is unknown.
`matchSummary.near.bodyMatched` counts the other records with a term in `body`, and
`nearMatched` how many of those are `true`; their ratio is what a proximity rule of `N`
words would keep of the body matches, for these terms and this text.

### 4.12 Reading PST exports (phase 9, issue #212; being built)

**Status.** The maintainer decided on 29 December 2026 to build this, with the reader of our
own (section 12.5, question 13), after past exports made in the Purview portal were read with
libpff (`docs/api-notes.md`, "Past exports made in the portal"). They stand in for PR 9.2's
prototype. This list and section 4.13 say what those observations changed, and take the place
of any text below in this section that differs:
- **A compressed `.pst` is not decompressed.** Every `.pst` seen was stored (Observed), so a
  stored entry is read in place and a compressed one is `PstUnreadable`, which says why.
  Question 2's temporary file, its `scratch/` directory and its size cap are not built:
  they would write people's mail to disk for a case no export has shown. A stored entry
  needs no cap, since its window cannot pass the end of the zip. PR 9.0 still records the
  method of a search's export made by the tool.
- **Copies agree when they are the same message.** Rows of one key in one `.pst` differ in
  `Location ID`, `Immutable ID` and size in every repeat seen, and in some also in the
  received time or `Has attachment` (Observed), so the agreement rule of question 4, which
  exempted `immutableId` alone, would have joined none of them. Rows now disagree
  (`JoinAmbiguous`) only when they differ in `class`, `sender`, `date` or `title`. A row
  field on which the rows of a key differ is `null` in the records of that key: nothing pairs
  one of its rows with one of its items, so none is given a location or an Immutable ID that
  may be another's. `immutableId` and `locationId` name one copy, so they are `null` whenever
  the key has more than one item, even when it has one row. A filter set selects the key when
  one of its rows passes the whole set, and `--immutable-id` when one has the ID. All rows of
  the key take part, whether or not there are items enough for them. The `null` is for what is
  written: `--match` reads every row's title, sender and conversation name, and an item has an
  attachment when any row says so.
- **A key's rows join only as many items as there are.** When the report has more rows of a
  key than the `.pst` has items, a copy Purview says it exported is missing: the excess,
  counted once, is `RowsUnjoined`. Nothing says which row's item is missing, so the excess
  counts in full when a filter, `--immutable-id`, or an `--entry` naming the `.pst` without
  `--item` selects the key. When it has fewer, every item still joins, as question 4 says.
- **The walk starts at the root folder and ends with the file's own index.** Every message
  node that no readable folder lists is listed too, with `folder` `null`, so a damaged
  folder loses a path and never an item. A folder that cannot be read, or an item kept
  hidden by the program that wrote it (an associated message), is counted under
  `PstUnreadable`.
- **Attached messages are read** (section 4.13), where question 5 and "`export attachment`
  on a PST" refuse them.
- **No part given is skipped.** Section 4.13 takes the place of the transcript rules of
  questions 4 and 6 and of "Refusals that stay": an `Items.` part is read whether or not a
  `PSTs.` part is given with it, its rows stay in the join, and what no reader reads exits 4.
- **A `.pst` is any `.pst` entry outside `SharePoint`**, at the top of the part too, as in a
  review set's export (`Exchange.001.pst`, Observed).
- **One node is one item.** A message node listed twice, in one folder or in two, is listed
  once, so it cannot stand in for a missing copy of its key; the repeat is counted under
  `PstUnreadable`.
- **`export read` counts rows too.** Rows with no key, or of an ambiguous key, that no item
  joins are `RowsUnjoined` there as in `export index` (it counted items alone).
- **libpff takes the place of `outlook-pst`** in every development check, questions 1 and 7 and
  PR 9.3 included. No PST crate is a dependency of any kind.
- **What PR 9.2 was to measure** is replaced by those exports for the format and by the
  budgets and tests of PR 9.3 on generated files. PR 9.0 gates only what `export create`
  downloads, not the readers.

This section first answered issue #165: what it would take for `export index`, `export read` and
`export attachment` to read the parts of an `export create --format pst` export, as they
read `.msg` exports today. Until phase 9's reading PRs land, the
readers keep refusing PST parts with `PstPart`, as section 3.5 describes. No crate was
built or run for this design: every claim about a crate below comes from reading its
published source (crate files read 13 December 2026, treated as untrusted and never
compiled), so none is Observed; they are Derived, from that source. Facts about a crate's
repository (releases, commits, open pull requests, licence) were read through the GitHub API
on 13 December 2026 and are given with that source rather than an evidence label, since the
labels of this document describe the service. Docs claims about the PST format come from
MS-PST revision 11.2 (18 February 2025) on Microsoft Learn. Claims about Graph's PST export
are Observed only where section 3.5 records the PST export first seen, which this tool did
not make, or where they name the PST export of a review set (`docs/api-notes.md`, "PR 10.0:
two exports of a review set"). That one is not a search's export, so what it showed stays an
Assumption for a search's until PR 9.0. Upstream issue and pull request numbers below are
those of the `microsoft/outlook-pst-rs` repository, written `outlook-pst-rs#N` so that they
are not read as this repository's.

**Recommendation.**
1. **Build it, in stages (Derived); "Status" above says what replaced the live check and the
   prototype it was to wait for.** The
   record shape, the body selection and the matching of section 4.11 carry over to PST
   items with small additions (question 5 below), so the value is high. What PST adds is a
   new container format, larger inputs and a different join.
2. **Do not ship `outlook-pst` 1.2.0 as a runtime dependency (Derived, from its source).**
   It is the best starting point there is, and the right development-only cross-check, but
   as published it can hang or exhaust memory on input the readers must treat as hostile,
   and no released version fixes that (question 1).
3. **Write a read-only PST reader of our own, `src/pst/`, for the subset the readers need,
   as was done for `.msg` (section 4.11, "Parser choice") (Derived).** It reads only
   Unicode PSTs, holds no write path, bounds every recursion and every allocation, and
   produces owned values that can cross threads. `outlook-pst` and libpff check it during
   development (question 7). If the maintainer prefers a dependency, the alternative is a
   released `outlook-pst` that fixes the items listed under question 1, pinned exactly,
   reached only through `read_from`, with the reading thread treated as able to hang
   (section 12.5, question 13).

**Question 1: which crate.** Each candidate was read from its crate file.

| Crate | Version, licence, Rust | Source | Fit |
|---|---|---|---|
| `outlook-pst` | 1.2.0 (17 March 2026), MIT, `rust-version` 1.82, edition 2021 | `microsoft/outlook-pst-rs`, a clean-room reading of MS-PST, with doc links to the specification | Best candidate; defects below |
| `outlook-pst-rw` | 1.2.14, MIT, 1.82 | a fork of `outlook-pst` adding Unicode-only creation and append; one maintainer | Writer, for fixtures at most |
| `outlook-pst-fixed` | 1.2.0, MIT, 1.82 | `outlook-pst` 1.2.0 with two read fixes | Provenance unverifiable |
| `outlook-pst-ost` | 1.3.0, MIT, 1.82; adds `flate2` | `outlook-pst` 1.2.0 with the same fixes and the Outlook 2013 OST layout | Provenance unverifiable |
| `pst-markdown` | 0.2.0, MIT OR Apache-2.0, 1.88, edition 2024 | item-at-a-time reading over `Read + Seek` with a block cache, built on `outlook-pst-ost`; renders Markdown | Wrong output layer; inherits the fork |
| `pstsmith` | 0.1.0, MIT, 1.88 | a reader and writer with EML and MBOX conversion, about 43,000 lines, of the same lineage: `outlook-pst`'s module layout and a licence that keeps Microsoft's copyright; `unsafe` only in an optional counting allocator | Too large and too new to depend on |

The repository the three fork crates name returned 404 through the GitHub API on
13 December 2026, so their changes cannot be traced to reviewed commits; each was
published on 3 November 2026 by one account. The rest of this answer is about `outlook-pst`
1.2.0.

- **Licence and dependencies (Derived, from its `Cargo.toml`).** MIT, as this repository.
  Runtime dependencies are `byteorder`, `thiserror` and `tracing`; `thiserror` is already a
  dependency here, and `byteorder` and `tracing` are already in `Cargo.lock` through other
  crates. Its `rust-version` 1.82 is below this repository's 1.100.
- **Maintenance (GitHub API, 13 December 2026).** Not archived. The last release is 1.2.0
  of 17 March 2026. The commits since then are CI and dependency updates and one fix,
  merged in May 2026 and not released: a deadlock in `root_hierarchy_table`
  (outlook-pst-rs#55). About a dozen fixes for real-world files were opened as pull
  requests between July and November 2026 and are still open (outlook-pst-rs#61, #62, #63,
  #65, #78, #86 to #91, #94 and #95), most with matching issues.
- **`unsafe` (Derived).** None in the crate's source.
- **Panics on malformed input (Derived).** No `unwrap`; ten `expect`s: eight on a heap
  page's fill levels, where every 4-bit value is valid, and two on CRC chunks of fixed
  length, none reachable from input as far as read; three `panic!`s in identifier range
  checks. A table context whose 4-byte offset is 0 or 4 can pass
  `TableContextInfo::new`, whose checks do not require 8, and then makes
  `vec![0; end_4byte_values - 8]` underflow, a capacity-overflow panic in a release build.
  Panics are caught by `catch_unwind`.
- **Faults that `catch_unwind` cannot catch (Derived).** These decide against shipping it:
  - *Deadlocks.* The reader is one `std::sync::Mutex`. `Store::root_hierarchy_table` holds
    it while `TableContext::read` takes it again (fixed by outlook-pst-rs#55, unreleased).
    The embedded-message arm of `Attachment::read` holds it while
    `Message::read_embedded` takes it again (outlook-pst-rs#82; the fix,
    outlook-pst-rs#65, is open). The Rust standard library's documentation says that
    locking a `Mutex` again on the thread that holds it may deadlock or panic. In 1.2.0
    this second deadlock is latent: `PropertyType::try_from` refuses `PtypObject` 0x000D
    (below), so an embedded-message attachment fails with an error before the second
    lock; fixing that refusal alone would expose the deadlock.
  - *Unbounded recursion.* `DataTree::blocks` and the sub-node tree's `find_entry` follow
    intermediate blocks without checking the level or remembering what they have seen, so
    a block that lists itself recurses until the stack overflows, which aborts the process.
  - *Memory amplification.* A property or attachment value is read whole with
    `read_to_end`. The data tree's `total_size` is never compared with what is read; no
    caller uses it. A data tree that lists one block many times yields that block each
    time, so a small file can describe a value of several gigabytes, and an allocation
    failure aborts.
- **Silent property loss (Derived).** The heap-tree readers in `ltp/tree.rs` stop at the
  first record that does not parse (`while let Ok(…)`, outlook-pst-rs#81), and
  `PropertyType::try_from` does not accept `PtypObject` 0x000D (outlook-pst-rs#80), so one
  such property can hide every property sorted after it with no error. A message without a
  sub-node tree, which Outlook writes
  for an item with no recipient and no attachment, fails with `MessageSubNodeTreeNotFound`
  (outlook-pst-rs#78 and #62), and a stale `cFree` in a heap page map fails the whole heap
  node (outlook-pst-rs#78).
- **Input (Derived).** `UnicodePstFile::read_from` and `AnsiPstFile::read_from` take a
  `Box<dyn Read + Seek>`. `open` and `open_store` also try to open the file for writing,
  and on failure keep an error that holds the path; the readers would never call them.
  The store, folders and messages are `Rc` values with `RefCell` caches, so they are not
  `Send`: all PST reading has to stay on one thread.
- **Coverage (Derived).** ANSI and Unicode PSTs are both read. String properties come back
  raw, as `String8` bytes and `Unicode` UTF-16 units, so decoding stays with the caller,
  as in `msg/props.rs`. Bodies are ordinary properties, 0x1000, 0x1013 and 0x1009; the
  crate decodes none of them, and its examples decode compressed RTF with Microsoft's
  separate `compressed-rtf` crate. Recipients are the rows of the recipient table, read
  through `TableContext::read_column`. `Message::read` takes a property-id filter, but
  `Attachment::read` reads every property of the attachment, 0x3701 included, and clones
  the data, so even the attachment's MIME type costs its whole content. The low-level
  property-context and heap traits are `pub(crate)`, so a caller cannot read one property
  of an attachment on its own. A folder's contents table is read whole. The B-tree page
  caches are `BTreeMap`s that only grow.

libpff (LGPL-3.0) and libpst's `readpst` (GPL-2.0), licences as the GitHub API gives them,
are C. They cannot ship (`AGENTS.md`), and serve only as
development-only cross-checks (question 7).

**What our reader reads (`src/pst/`, Derived from MS-PST).**
- **Node database (NDB) layer:** the Unicode header, the node and block B-trees, blocks
  with their trailers, data trees (XBLOCK, XXBLOCK) and sub-node trees. MS-PST 2.2.2.6
  allows any `wVer` of 23 or more for Unicode, 14 or 15 for ANSI, and 37 for data that may
  be protected by Windows Information Protection (Docs). The reader accepts `wVer` 23 only,
  and `bCryptMethod` `NDB_CRYPT_NONE`, `NDB_CRYPT_PERMUTE` or `NDB_CRYPT_CYCLIC` only
  (Docs); anything else, `NDB_CRYPT_EDPCRYPTED` (0x10) and the 4 KiB-page layout of
  offline storage table (OST) files included, is `pstUnsupported` until a file shows it.
  Allocation maps, the density list and every write structure are not read.
- **Bounds on every walk (Derived from MS-PST's levels).** Walks are iterative. A data
  tree has at most two levels (XBLOCK 1, XXBLOCK 2) and a sub-node tree at most one
  (SIBLOCK 1, SLBLOCK 0) (Docs). The header gives no B-tree depth, so each B-tree page's
  `cLevel` must be exactly one less than its parent's, under a small fixed cap set in PR
  9.3. Within one data tree or sub-node tree each block may be referenced once only, so a
  tree that repeats a block, on one path or across branches, is refused; and a data
  tree's `lcbTotal` is checked against its declared children before anything is
  allocated, then against the bytes read.
- **Lists, tables and properties (LTP) layer:** the heap-on-node, the B-tree-on-heap (an
  unreadable record is an error, never the end of the list; its index levels must
  decrease, and a heap identifier met twice in one walk is refused), property contexts
  and table contexts, with each offset checked before use and no arithmetic that can
  wrap.
- **Messaging layer:** the store's interpersonal message (IPM) subtree, folder hierarchy
  and contents tables, messages,
  the recipient table, the attachment table and attachment objects. A message with no
  sub-node tree has no recipients and no attachments.
- **Budgets, charged before allocation.** Each item has a byte budget: `--max-entry-bytes`
  in `export read` and `export attachment` (`export read` finds an item's row, before it
  reads the item, under the default budget when that is larger), and in `export index`, which has no such flag
  and reads only `limits`, the same built-in default of 64 MiB (it gets no such flag:
  section 12.5, question 14): every byte read for the item (heap, sub-node, table and
  property data, recipients and attachment rows) counts against it, charged from the
  declared size before the buffer is allocated, so a value or table that would pass it is
  not read (`entryTooLarge`, as today). The walk outside items (store, folder hierarchy
  and contents tables) has its own built-in byte and row budgets per `.pst`. The folder
  walk keeps the set of folders visited, refuses one met twice, and caps its depth. Page
  and block caches are bounded and evict. The values of these built-in caps are set in
  PR 9.3 from PR 9.2's measurements.
- **Threading:** the reader's types are owned and `Send`. An item leaves the reader as an
  owned set of property values, so the `.msg` workers' body and matching code runs on it
  unchanged.

**Question 2: reading a PST inside an items zip.** A deflated zip entry offers no `Seek`,
and PST reading seeks throughout the file (Derived), so a deflated `.pst` cannot be read in
place. `zipread::Bounded` makes a seekable window over the zip file, but only over stored
bytes. So:
- **A stored entry** (method 0, no encryption, compressed size equal to uncompressed in
  the central directory) is read in place through a window from the entry's data start to
  its end. The local header may carry zero sizes with a data descriptor (flags 0x0808,
  Observed on `.msg` items parts, `docs/api-notes.md`), so the sizes come from the
  central directory; the window must end at or before the zip's end record, and the
  PST size cap applies. Unlike `zipread::Bounded`, whose `seek` passes `SeekFrom::Start`
  through, the window refuses any seek outside it. Nothing is extracted.
- **A deflated entry** is decompressed into a temporary file and read from there, the one
  exception to section 4.8's rule that entries are never extracted to disk. The
  guarantees differ by platform (Derived; `tempfile`'s own unlink on Unix ignores a
  failure, so the tool does these steps itself or checks them):
  - Unix: the file is created new (`O_EXCL`, mode 0600) and unlinked, and the unlink must
    succeed before any byte is written, else the run stops. A crash then leaves no file.
  - Windows: the file keeps its name in the directory until its handle closes; it is
    opened delete-on-close without delete sharing, so the system removes it when the
    process ends. A machine that stops abruptly can leave it (Assumption), so each run
    first removes the tool's leftover files there, skipping any another run holds open.
  Its directory is `scratch/` below `Env`'s data directory root, the root downloads use
  when `defaults.data_dir` names none: in production the platform's own
  (`config::data_dir()`, `dirs::data_local_dir()/purview`), and in tests the directory a
  test sets, so no test touches real user state. `scratch/` is created 0700 through
  `config::ensure_private_dir`, which checks only the final path, so the root is checked
  with `config::check_dir_kind` first, after `config::normalise` as `download.rs` does,
  since a trailing separator would make the check follow the link, and refused if it is
  a link. `defaults.data_dir`
  from `config.json` is not used, so
  `export read` and `export attachment` still read no configuration; `export index` reads
  only `limits`, as today (Derived, from `src/config.rs` and `src/export/`). The
  decompression runs under
  `ZipLimits`: the entry's declared size, the bytes actually written and the 1,000:1 ratio
  are all checked. The cap on one `.pst` is a new built-in limit, separate from
  `--max-entry-bytes` (64 MiB per `.msg` or per PST item, section 4.8), which a `.pst`
  far exceeds. Only one `.pst` is decompressed at a time and its file is closed before the
  next, so the disk used is one PST; a pass that needs a `.pst` again (the pre-scan of
  question 4, the second pass of `--thread-dedup`) decompresses it again. A write that
  fails, such as a full disk, ends the run with an error that names no path.
- Which of the two Graph uses for a search's export is Not checked: section 12.2 item 10
  already lists the compression methods of large exports as unobserved, and PR 9.0 records
  it for `.pst` entries. A review set's export stored them (Observed).
- A `.pst` extracted by hand is not accepted as an input, so the zip readers stay the only
  way in (section 12.5, question 14).

**Question 3: memory and speed.** No figure is given: nothing was run. Derived from the
design:
- Memory is the window of section 4.11 (`W = 2 × jobs` items, each bounded by the per-item
  budget), the bounded page and block caches, the contents table of the folder being
  walked, the pre-scan map of the `.pst` being read (question 4, freed after it), the
  report's join map, and the state every `export read` run keeps already: two 32-byte
  digests per distinct message for the count of repeats, held for the whole run with or
  without `--thread-dedup` (section 4.11; `src/export/read.rs`). A PST's size does not
  enter the bound, because items are read one at a time; a multi-gigabyte PST costs disk
  (question 2). The run-wide digests grow with the distinct messages across every part,
  as they do for `.msg` exports, so a built-in cap on the items one run reads, set in
  PR 9.3 with the other caps, ends a run past it with exit 4 and a reason (`TooManyItems`)
  rather than letting that state grow without limit; nothing spills to disk.
- That is the streaming bound, for JSON Lines output. Under `--json` the document is
  buffered whole, as for `.msg` exports today: at most 10,000 records without
  `--force-buffer`, and with it as many records as the run reads, each up to its item's
  record size. A PST's item count is not known before its walk, so `export read`'s check
  before admission (`inputs.items` against the limit, `src/export/read.rs`) cannot see
  it: for PST parts the count is taken while reading, and the run is refused once it
  passes 10,000, before any record is written, since the document is still buffered:
  exit 1, the error document alone on stdout, and nothing on stderr.
- PST reading is serial on the reader thread, because the B-tree walks share one file
  position. That thread runs outside the workers' `catch_unwind` today, so the PST open
  and walk, and each item's read, run under their own `catch_unwind`: a panic opening or
  walking a `.pst` is `PstUnreadable`, a panic reading an item is that item's
  `pstItemUnreadable`, and a worker's panic on a PST item gives `pstItemUnreadable`
  rather than the hard-coded `cfbInvalid`. The bounds above exist because a hang, an
  abort or an allocation failure cannot be caught this way; the parse workers do the
  CPU-heavy part, HTML conversion and matching, as
  today. Whether the serial walk limits throughput on a multi-gigabyte PST is the
  prototype's first measurement (PR 9.2).
- **Byte-identical output for every `--jobs`.** The reader alone fixes the order: zips in
  argument order, `.pst` entries in central-directory order, folders depth-first in
  hierarchy-table row order from the IPM subtree, and items in contents-table row order.
  That order is a property of the file, so it is the same on every run. Workers only
  transform owned values, and the reorder buffer, the window and `--thread-dedup` stay as
  they are. The key pre-scan of question 4 runs on the reader thread before a `.pst`'s
  first item is admitted, so it changes no order.
- The memory test of section 8.7 gains a PST variant: 20,000 generated items of about
  300 KB in one generated PST, peak resident memory under the same 300 MB, ignored by
  default.

**Question 4: joining items to report rows, and `export index`.**
- An item in a PST has no `Target path` of its own (Docs, MS-PST: items are nodes). In the
  PST export first observed, each mail row's `Target path` named a `.pst` inside the `PSTs.`
  part (Observed, section 3.5); the form of the path inside the `.pst` was not recorded. In
  a review set's export it was `Items` and one more segment, not always the subject
  (Observed).
  Today's code reads only a row's first component, the part name, to recognise a PST
  export (`is_pst_part_name`); the folder-then-subject path in `tests/indexes.rs` is
  synthetic, not an observation.
- **Key.** An item joins a row only when the row's `Target path` names the item's part and
  `.pst` entry, and the item's `PidTagInternetMessageId` (0x1035) equals the row's
  `Internet message ID`. Scoping by `.pst` keeps one message held in several mailboxes
  apart if each `.pst` holds one mailbox (Assumption, question 6). The Immutable ID is
  used only if PR 9.0 finds a property
  that carries it; MS-PST names none (Assumption). The five-field hash of `report::items`
  is not used: it hashes the report's own text for date and sender, which an item's
  properties do not reproduce exactly (Derived, from `src/report/items.rs`).
- **Reading the key.** The contents table template has no `PidTagInternetMessageId`
  column (Docs, MS-PST 2.4.4.5.1), so the key is read from each message's property
  context, that one property alone, unless PR 9.0 finds Graph's writer adds the column.
- **Pre-scan.** Items stream, so an item's `keyCopies` must be known before it is
  written; whether a key is ambiguous is known from the report alone (below). With `--report`, before a `.pst`'s first item is
  admitted, the reader reads every item's key and counts them in a map of SHA-256
  digests, about 32 bytes and a count per item, held for that `.pst` only (Derived),
  under the per-`.pst` row budget.
- **Copies of one message.** One message often sits in several folders of one mailbox,
  such as Sent Items and Inbox for mail sent to oneself (Assumption for Graph's PSTs;
  PR 9.0 measures, as a ratio, how often a key repeats inside a `.pst`). So the rows and
  items of one key in one `.pst` are taken together: every item with the key joins the
  first such row in report order, every such row counts as joined, and each of those
  records, in `export index` and `export read` alike, carries `keyCopies`, the number of
  items in the `.pst` whose key was read and is that key (`null` when not joined, and on
  `.msg` records); an item whose key could not be read is not counted, and
  the reason that reports it (`ItemsTooLarge` or `JoinKeyMissing` in `export index`,
  `ItemsFailed` or `JoinKeyMissing` in `export read`) says the count may be short. The
  pre-scan reads every item of the `.pst` whatever `--item` or `--immutable-id` selects, so
  when a key it could not read belongs to an item the selection skips, `export read` warns
  with the number of such items, naming no item, so a short `keyCopies` is never silent. It
  is a per-`.pst` number from the join, distinct from `--thread-dedup`'s `copies`, which
  counts repeats across the whole run. If PR 9.0 shows that a row's `Target path` gives
  the item's folder, rows and items are paired by folder first.
- **Rows grouped before duplicate paths are counted.** `Join::add` keeps one row per
  `Target path` and counts the rest as `repeated`, which `export index` adds to
  `RowsUnjoined` (`src/export/join.rs`, `src/export/index.rs`). Rows in a `PSTs.` part are
  instead grouped by part, `.pst` entry and key before that check, so copies whose paths
  repeat are not counted as repeated; the repeated-path rule stays for `.msg` rows. The
  rows of a skipped transcript part (below) are set aside at the same point, once
  `normalise_target_path` has split out the part name and before `repeated` and
  `Join::left` count anything; a row with no usable path is still `unusable`.
- **Agreement.** The rows of one key agree when they are equal in every row field either
  reader shows, selects or filters on: `export index`'s row fields (`key`, `keyKind`,
  `class`, `date`, `sender`, `senderDomain`, `recipientCount`, `title`,
  `conversationType`, `workload`, `hasAttachment`, `internetMessageId`, `locationId`,
  `exportStatus`), `export read`'s (`date`, `workload`, `conversationName`, `locationId`,
  `exportStatus`) and the fields the `parse items` filters read. `immutableId` is the
  exception: each copy is a separate mailbox item and may have its own Immutable ID
  (Assumption; PR 9.0 measures whether copies in one `.pst` share one). Rows of one key
  that differ only in `immutableId` still join; the records then give `immutableId`
  `null`, and `--immutable-id` selects the key's items when it equals any of the key's
  rows' IDs.
- **Ambiguity.** Only when the rows of one key in one `.pst` do not agree, so that which
  row belongs to which item cannot be told, do none of them join; a new reason,
  `JoinAmbiguous`, gives the count. The choice between this rule and the stricter one,
  where any repeated key is ambiguous, is section 12.5, question 16.
- **No key.** An item or row with no Internet message ID cannot join; `JoinKeyMissing`
  gives the count. Items such as drafts and some calendar items may have none
  (Assumption).
- **An item past its budget.** In `export read` it is `entryTooLarge`, as today, under
  `ItemsFailed`. `export index` records have no `error` field, so there such an item,
  met in the pre-scan or the walk, is still listed, with `joined: false` and the
  contents-table fields it has, counted by a new reason, `ItemsTooLarge` (exit 4), and
  not under `JoinKeyMissing`; the remaining items are listed as usual.
- **Exit codes follow today's rules.** In `export index` every unjoined item or row
  makes exit 4, as `EntriesUnjoined` and `RowsUnjoined` do. In `export read` only an item
  read without a row (ambiguous or keyless included) makes exit 4, as `ItemsUnjoined`
  does; rows without an item stay counted in the summary (section 3.5), so `JoinAmbiguous`
  and `JoinKeyMissing` there count items only (section 12.5, question 16).
- **`export index` on a PST part** lists one record per item, from a walk of each `.pst`'s
  folders and contents tables that reads no message body: `entry` (the `.pst` entry name),
  `part`, `item` (below), `folder`, and from the contents table `itemClass`, `itemSize`
  (`PidTagMessageSize`) and `itemDelivered`, named apart from the row's `class` and
  `date`; with `--report`, the join and the row's fields as today. Section 4.8's
  `compressedSize` and `size` keep their meaning, the `.pst` entry's sizes, so they repeat
  on every item of one `.pst`. A `.msg` record gains the new keys as `null`, so every
  record has the same keys. Section 3.5's rule that every input is checked before any
  output still holds for what can be checked cheaply: every zip is opened and listed,
  its PST refusals and limits applied, the report read whole, and, when any zip lists a
  deflated `.pst`, the `scratch/` directory checked, before any record or warning; under
  `--json` the warnings wait for the document, as `export read`'s do (today `export index`
  prints them first). For a PST part the validated zip's handle is kept open through the walk, as
  `export read` keeps its inputs, instead of being closed before the next zip is opened.
  What lies inside a `.pst` is checked only while walking it, so a `.pst` whose container
  or content fails then, including a decompression that trips `ZipLimits`, is
  `PstUnreadable` (exit 4, after the records of earlier `.pst` files), not a command
  error. A local failure of the temporary file (a write or a Unix unlink, question 2)
  still ends the run with an error after any records already written. A PST's item count is known only from its walk:
  `--json` without `--force-buffer` counts items as they are listed, and refuses the run
  once the count passes 10,000; since `--json` buffers the whole document and its warnings,
  no record or warning has been written when it refuses, and the error document is all
  it prints. A part
  that holds a `.pst` that cannot be opened
  exits 4 with `PstUnreadable`. There is no summary-only form that lists `.pst` entries
  without opening them (section 12.5, question 14).
- **Item identifier.** `item` is the message's node identifier (NID) as 8 hexadecimal
  digits, unique and stable within one `.pst` (Docs, MS-PST). `entry` plus `item` names an
  item as `entry` alone does in a `.msg` export, so `item` is kept wherever `entry` is:
  in the `redactionFailed` records of `export read` and `export index`. A `.pst` entry's
  name can hold the mailbox address (`Exchange/<mailbox>.001.pst`, Observed), so the stderr
  list of items with an error, which shows an entry only in the `.msg` export form,
  shows a PST item by the part's place among the parts given (as it shows every item
  today), the `.pst`'s position in that part, from 1, and its `item`, never the entry
  name; positions restart in each part and node identifiers repeat across files, so all
  three are needed. `--entry` selects a `.pst`; a new `--item` (repeatable) selects items
  within
  it. `--item` needs exactly one `--entry` that names a `.pst`, narrows that entry (the
  two are ANDed, unlike `--entry` and `--immutable-id`, which select the union), is
  refused for a `.msg` entry, and an `--item` that matches nothing counts under
  `SelectionUnmatched`, as an unmatched `--entry` does (section 12.5, question 14).

**Question 5: one record shape for both formats.** PST and `.msg` both store MAPI
properties of the same messages (Docs, MS-PST and MS-OXMSG), so section 4.11's properties
come out of a PST message's property context with the same ids and types (Derived). The
differences:
- **Bodies.** `PidTagHtml` (binary, decoded with `PidTagInternetCodepage`), `PidTagBody`
  and `PidTagRtfCompressed` are message properties as in `.msg` (Docs). `msg::body::select`
  and `decode_html` already take values, not streams (Derived, from `src/msg/body.rs`), so
  body selection, `rtfOnly`, `attachmentOnly`, `emptyBody` and `noBody` carry over.
- **Strings.** A Unicode PST stores strings as UTF-16, as `.msg` does for type `001F`
  (Docs). `PidTagSubject` can begin with 0x01 and a length character marking the prefix
  (Derived, from `outlook-pst`'s example decoder); the reader strips that marker.
- **Recipients.** In a PST they are rows of the recipient table, not storages, and only
  the table's columns exist (Docs, MS-PST). `PidTagDisplayName`, `PidTagEmailAddress` and
  `PidTagRecipientType` are in the table's template (Docs, MS-PST 2.4.5.3.1);
  `PidTagSmtpAddress` is not, so an
  internal recipient may show only an Exchange address unless Graph's writer adds the
  column (Assumption; PR 9.0 checks). Where the SMTP address is missing, `address` holds
  what the item records, as section 4.11 already says of any address type.
- **Attachments.** The attachment table's template gives size, `PidTagAttachFilenameW`
  (0x3704), method and rendering position (Docs, MS-PST 2.4.6.1.1). The long file name
  (0x3707) and the MIME type (`PidTagAttachMimeTag`) are read from the attachment object,
  without its data, since our reader reads properties one at a time (Derived).
- **Transport headers, `PidTagConversationTopic` (0x0070), which section 4.11 reads,
  `PidTagConversationId` (0x3013), which the issue names, times and the senders** are
  ordinary message properties (Derived).
- **Named properties** live in the store's name-to-id map, not in each item (Docs). No
  property section 4.11 reads is named, so none is needed now.
- **Record additions.** A PST record keeps every field of section 4.11 and adds `item`,
  `folder` and `keyCopies` (question 4; a number, so not wrapped). `folder` is the folder
  path as text from the tenant, and `export index`'s `itemClass` is the message class the
  sender's client wrote, so both join `output::UNTRUSTED_KEYS` (which covers `class`
  today, not differently named keys) and are sanitised for the terminal. A `.msg` record
  gains all three as `null`, so every record has the same keys. New `error` value:
  `pstItemUnreadable` (the item's node or property context cannot be read; the walk
  continues; it counts under `ItemsFailed`). A `.pst` that cannot be opened, or that the
  reader refuses (`pstUnsupported`), writes no record of its own: the run continues with
  the next `.pst` and exits 4 with the reason `PstUnreadable`, whose message gives the
  counts of each cause, never a name.
- The Copilot exclusion keys on the message class (`is_copilot_class`), which a PST item
  has as `.msg` does (Derived).

**Question 6: what Graph's PST export holds.**
- Mailbox files: Learn's `exportFormat` enum says "Individual .pst files for each
  mailbox" (Docs). It does not say one file per mailbox, and Purview splits large PSTs
  (Docs, Purview's eDiscovery limits page), so how many files a mailbox fills, and
  whether one file ever holds two mailboxes under the tool's options, are Assumptions
  until PR 9.0.
- Parts and names: Observed for one export not made by this tool (section 3.5): a
  `PSTs.001.<export name>.zip` part holding `Exchange/<mailbox>.001.pst` files. How many
  `.pst` files one mailbox fills, and how many `PSTs.` parts one export has: Not checked.
- The next four points are Not checked for a search's export. In a review set's export
  (`docs/api-notes.md`, "PR 10.0: two exports of a review set", Observed) the messages lay in
  one folder, `Items`; the header was Unicode with the permute method; every message had
  `PidTagInternetMessageId` and every recipient row `PidTagSmtpAddress`; and Teams messages
  were in the `.pst` with the class `IPM.SkypeTeams.Message`.
- Folder layout inside a `.pst`: Not checked.
- Unicode or ANSI, and the encoding (`bCryptMethod`): Not checked. Unicode is an
  Assumption: ANSI PSTs are limited to 2 GB (Docs, MS-PST).
- Whether items carry `PidTagInternetMessageId`, and whether recipient rows carry
  `PidTagSmtpAddress`: Not checked.
- Teams items: in the observed export, the `Items.` part held one Teams transcript as
  `TeamsMessagesData/item.html`, outside any `.pst` (Observed, section 3.5). Whether Teams
  items also appear inside a `.pst`, and in what class, is Not checked. Reading HTML
  transcripts is outside this design.
- Copilot conversations: Not checked.
- Each of these is added to PR 9.0's scope (section 11).

**Question 7: fixtures and cross-checks.**
- **Fixtures are generated at test time.** The public-data lint refuses files it cannot
  read as UTF-8 (`tests/fixture_lint.rs`), so no `.pst` is committed. A new
  `tests/support/pstgen.rs`, like `msggen`, writes minimal Unicode PSTs with synthetic
  `contoso.example` data: one store, an IPM subtree, nested folders, messages with HTML,
  text or compressed-RTF bodies in several code pages, recipients and attachments,
  embedded messages, and both crypt methods. It also writes the hostile cases a correct
  writer never makes: a data tree or sub-node tree that refers to itself, a data tree
  whose blocks repeat, a wrong `lcbTotal`, table offsets of 0 and 4, an unparseable
  heap-tree record, and truncated files. Each must give an item error or `PstUnreadable`,
  never a hang, abort or panic.
- **Independent readers check `pstgen`.** `outlook-pst` is added as a dev-dependency only,
  pinned exactly, to read the well-formed generated files (never the hostile ones) and
  compare subjects, senders, recipients, attachment names and body bytes with our reader.
  Its 1.2.0 cannot read embedded-message attachments or messages without a sub-node tree
  (above), and `Store::root_hierarchy_table` can deadlock, so the comparison covers the
  other cases only and starts from the IPM subtree's entry id. Embedded messages and
  messages with neither recipients nor attachments are checked against libpff (PR 9.7).
  A writer crate such as `outlook-pst-rw` or `pstsmith` is not needed: a writer from the
  same lineage as the checking reader would share its reading of the specification.
- **Development-only cross-check against libpff**, as `msg-crosscheck.py` does with
  `extract-msg`: `tests/scripts/pst-crosscheck.py` reads each `.pst` of a part with libpff's
  Python binding, pinned under `uv`, and compares it with `export read`'s JSON Lines: the
  items each lists, and each item's folder, class, Internet message ID, subject, from and
  sender, recipients in order, times, headers, attachments (name, size but for a message, whether a message) and body
  words. The binding does not open an attached message, but gives the block of its
  properties, which must hold the class, subject and ID our reader gives; a message attached
  to that one is checked by `pstgen` only. A body from RTF is counted apart. It prints counts
  only, never a value. CI runs it with `--strict` on the generated PSTs, one of each
  encoding, whose RTF is stored uncompressed (`src/msg/rtf.rs` covers the
  compressed form); a maintainer runs it by hand on a private export and publishes only ratios or
  orders of magnitude. On two real exports the readers agreed on every field of every item
  (Observed). It does not ship, so its licence does not reach the binary.

**`export attachment` on a PST.** The same rules as section 4.11, with `--entry` naming
the `.pst` and `--item` the item; `--item` is required for a `.pst` and refused for a
`.msg`. The attachment's data is read under the item budget, and an attached message is
refused as in section 4.11. Section 4.11's file name comes from the entry's stem and the index,
which for a PST could hold the mailbox address and would repeat for every item of one `.pst`,
so a PST attachment's file is
`pst-<part number>-<position of the .pst in the part>-<item>-attachment-<index>`, with the
extension section 4.11 chooses when there is one, still created new. The part number is
the digits after `PSTs.` in the part's name
(`PSTs.001.…` gives `001`), never the rest of the name, which holds the export's name;
positions restart in each part and node identifiers repeat across files, so both are
needed. When the part's name (the manifest's server name, else the zip's own name) has no
digits there (one to nine), as after a rename with no usable manifest, the part number is the fixed
`000`, never any part of the file's name. Two such parts written to one `--out` can then
meet the same name: the file is created new, so the second is refused, never overwritten,
with a message suggesting another `--out`. The result gains `item`, `null` for a `.msg`.

**Refusals that stay.** Each reader keeps its `PstPart` refusal, exactly as section 3.5
describes, until the PR that teaches it PST (section 11: PR 9.4 for `export index`, 9.5
for `export read`, 9.6 for `export attachment`) removes it, and from then on that reader
reads a PST export's report instead of refusing it. Each of those PRs also updates the
text that names the readers that do not read PST: the shared `PstPart` message
(`export::index::pst_export`), the plan's warning for `--format pst`
(`commands/report.rs`, `PST_WARNING`), the Clap help in `src/cli.rs` (`export create`'s
sentence that the three readers do not read PST, `export attachment`'s sentence that a
PST part and a `.pst` `--entry` are refused with `PstPart`, `export read`'s promise of
reading in memory with nothing extracted, and, in PR 9.4,
`export index`'s help, which promises a listing of the central directory with one record
per entry),
`docs/safety.md`, the manual page and `SKILL.md`, with a test of the message. The action
advice in `export read`'s stderr summary, which
gives `export attachment <items.zip> --entry <entry> --out <dir>` for items with an
attachment, gives the PST form (`--entry` naming the `.pst` and `--item`) from PR 9.6 on,
and until then offers no `export attachment` command for a PST item; PR 9.5 and PR 9.6
each test it.

A PST export's `Items.` part that holds neither a `.msg` nor a `.pst`, such as the Teams
transcript part observed, holds nothing these readers read. Both of today's detections
stay: the `manifest.json` beside it naming a `PSTs.` part of the same operation, and,
without a manifest, `--report` rows whose `Target path` is in a `PSTs.` part, checked
after the report is read and before any output. When such a part is the only content
given, it is still refused with `PstPart`, with a message saying that it holds no item
these readers read, so that a run over it never exits 0 having read nothing. When it is
given beside a `PSTs.` part of the same export, as `SKILL.md` advises passing every part,
it is skipped with a warning that names no file and counted in the summary. Its report
rows are taken out of the join with it: `Join::left` counts any row of a given part not
taken as unjoined (`src/export/join.rs`), so the skipped part's rows are counted
separately, as rows of a skipped part, and never make `RowsUnjoined` or exit 4.

### 4.13 Accounting for everything in an export (issue #212; being built)

People answer data subject access requests with these exports, so a reader that leaves
something out without saying so does harm. The rule: **every entry of every part given, and
every row of the report given, ends in exactly one of these states, and each state is
counted on stderr.**

| State | Meaning | Exit code |
|---|---|---|
| read | the item's content is in its record | 0, or 4 if it has an error or lacks an attachment its row gives it |
| listed | described by its row and size, not opened: a document, and in `export index` every item | 0 |
| left out | not written because the person asked, by a filter or a selection, or because it is a Copilot conversation without `--include-copilot` | 0 |
| not exported | Purview's report says it did not export it | 4 |
| part not given | its row names a part that was not given | 4 |
| unjoined | a row whose item its part does not hold, or an entry with no row | 4 |
| not understood | content that no reader reads | 4 |

So a run of `export read` that exits 0 has read every message it was asked for, and its summary
says how many documents are listed and not opened and how many Copilot conversations were left
out. Documents keep exit 0 because an export with files would otherwise never exit 0, whatever
the person did; `export document` writes each one out. What the exports hold is in
`docs/api-notes.md`, "Past exports made in the portal".

**Recognising entries.** An export made with friendly names has no 32-digit entry names:
an item keeps its folder path and a name made from its subject, title or file name
(Observed). So an entry is recognised by where it lies and, when a report is given, by its
row, not by its name's form:

| `kind` | Entry | What the readers do |
|---|---|---|
| `message` | an item of a `.pst`, or a `.msg`, anywhere outside `SharePoint` | read |
| `document` | any file below `SharePoint`, a `.zip`, `.csv`, `.msg` or `.pst` a person stored there among them | listed with its row's fields; `export document` writes it |
| `transcript` | an HTML file outside `SharePoint` that is a Teams transcript | read, one record per message |
| `notUnderstood` | anything else: an HTML fragment, a picture, `IPM.File.TeamsConversation` JSON | listed, exit 4 `ContentNotUnderstood` |
| `notExported` | none: a row with a `Status` other than `Successful` | listed with `entry` `null`, `exportStatus` and `exportError` (`Error detail`), exit 4 `ItemsNotExported` |

`kind` is a new field of every record of `export index` and `export read`. A nested file is
never taken for the export's own report or `.pst`: `refuse_report_files` and the PST tests
look only outside `SharePoint`. `export document` takes any entry the table calls a document,
in an `Items.` part of a PST export too, where it refused that part before. A friendly name
is a person's text, so stderr shows an item or a file only by its part's place and its place
in the part, and gives the entry only when it has the 32-digit form, as today. For the same reason
`export document` and `export attachment` name the local file of a friendly entry from 32 digits
of the entry's SHA-256, `document-<digits>` and `item-<digits>-attachment-<index>`.

A review set's PST export skips the rows of an email's native attachments (`Status`
`Skipped`, `Error detail` `Skipped email native attachment`), since each is inside its email
(Observed, one export; `docs/api-notes.md`, "PR 10.0"). These count under `ItemsNotExported`
like any other row Purview skipped, and the message says how many of them there are and that
Purview leaves such files inside their email. The tool does not check that they are there: a row
can name a member of an attached archive, and one name can stand for two files.

A folder entry, one whose name ends in `/` and that is empty, holds nothing and is only counted;
one that is not empty is `notUnderstood`. An entry not understood that has no row either is
counted as not understood alone. `export index` opens no message, but it reads each HTML
file, under the item budget, to tell a transcript from a fragment, and lists the file once, with
`messages`, how many it holds. A file with text outside its messages has the one state
`not understood`, though the messages in it are written. `unjoined` applies only when a report is
given.

`exportError`, `dateText`, `messageLabel`, `reactions` and `fileLinks` hold tenant text and join
`output::UNTRUSTED_KEYS`, with what is nested in them; so do `folder` and `itemClass`
(section 4.12).

**Attachments the report alone knows.** On one real export the report's `Has attachment` was
true for about one message in seventy that lists no attachment, and libpff found none either
(Observed). Their bodies hold no link or picture that explains it, so the cause is Not checked.
`export read` gives each such message `attachmentsMissing` true and exits 4 with
`AttachmentsMissing`. The field is false for a message that lists an attachment or whose row says
it has none, and `null` with no row, with a row that does not say when it lists none, for a transcript, whose files
and pictures have fields of their own, for a record that is not a message and for a message that
could not be read. Where several rows can be the message's, as for a repeated ID in a `.pst`, one
is enough: a bare copy can be named for the attachment of another copy, because the report does
not say which copy is which, and none is missed. Neither `--dedup` nor `--thread-dedup` drops such
a message, since the exit code is about it. `export index` opens no message, so it gives the row's
`hasAttachment` alone.

**Rows.** `export read` with `--report` adds the exit-4 reasons `RowsUnjoined` and
`PartMissing`, as `export index` has them. Before, it counted those rows on stderr alone and
exited 0. Filters apply to a row before it is counted, so with a filter the reasons count the
rows that pass it: a missing message that the filter asks for is never hidden by the filter.
The same holds for `ItemsNotExported`. With `--entry`, `--item` or `--immutable-id` the run
asks for named items, and `SelectionUnmatched` reports each one not found, so the rows outside
the selection are left out. A row of the selection still counts: a second row naming a selected
entry, a row with a selected ID in a part not given, and, for an `--entry` that names a `.pst`
without `--item`, every row in that `.pst`. An `--immutable-id` that Purview did not export gives that row's
`notExported` record. A row with no date that can be read passes `--since` and `--until`, whether
or not its item is there, since nothing shows that it falls outside them. With no report, both readers say on stderr that nothing shows whether
the export is complete.

**Attached messages.** An attachment that is itself a message has `message` in its entry of
`attachments`: the fields that an item's own content gives (`class`, `subject`,
`conversationTopic`, `internetMessageId`, the people, `sent`, `received`, `body`, `bodySource`,
`bodyTruncated`, `quotedCut`, `error`, `errorDetail` and `attachments`), to eight levels, all
under the item's one byte budget; one deeper has the `error` `attachedTooDeep`. It is `null`
for a file, unless the attachment in a `.pst` cannot be read in full, when it holds the error;
what was read of it, such as its name, is kept. Its 8-bit text is in its own code page or,
when it gives none, in that of the message it is in. `--wrap-untrusted` wraps every string
below `attachments`, the attached message's `error` and times among them.
An error there counts the item under `ItemsFailed`; the item's own `error` and content stay as
they are. A Copilot conversation is left out by its own class or its row's; one attached to a
mail item is read with the item, as its other attached messages are.
`--match` searches its subject, people, body and attachments' names as one field,
`attachedMessage`, in `matchedFields` and, for a weak term, `weakFields`. A record whose only
strong hit outside the address fields is there has the new `matchCategory` `attachedOnly`, which
is tried after `subjectOnly` and before `weakOnly`, since such a message can say as much about a
person as a body does. An attached message whose text could not be read leaves a record without a
hit `unchecked`, as an unread attachment does, and so does a file attached to it at any level; one
read whole, with no file, does not. A weak term there counts for `weakOnly` as one in `body` does. `--near`
stays a measure of the item's own body. This and `--dedup`, which
compares files too, are the exceptions to "an attachment's content is not read" (sections 1 and
4.11). `export attachment --index` takes a
path, `2.1`: attachment 1 of the message attached at 2; in the file's name it is written
`2-1`, since what follows a dot reads as an extension. A `.msg` holds an attached message as
a storage (Docs, MS-OXMSG 2.2.2.1), a `.pst` as a sub-node (Docs, MS-PST 2.4.6.2.2).

**Teams transcripts.** One HTML file holds one or more messages of one conversation. Each
gives one record, with `entry`, `part` and the file's row as for any item, and:
- `position`, from 1, and `messages`, how many the file has, and `fileNotUnderstood`, whether the
  file counts under `ContentNotUnderstood` (below); `export index` gives the last two too;
- `from` (name and address) and `to`, as the transcript gives them;
- `toCount`, how many recipients the file says there are: Purview's template lists at most ten,
  in the message's metadata, and leaves the visible line blank (Observed);
- `messageLabel`, what stands before the author, such as `Message edited`;
- `sent`, and `dateText`, the text it was read from. The dates are month first and in UTC
  (Derived: they match the row's `Date` to the minute); a text that does not read so gives
  `sent` `null` and keeps `dateText`;
- `body`, `reactions` (`name`, `address`, `reaction` and `dateText`) and `fileLinks` (`name` and
  `url`, the address without its query). The body is all of the message's container that
  nothing else here recognises, so that an unknown part is shown and not lost. The text of an
  app's card, JSON in Base64 in the attribute of a tag (Observed), is part of it, with the web
  addresses it shows, but not those its links and pictures lead to;
- `hasPicture`, whether it shows a picture. A message with no text but a picture or a file's link
  has the error `attachmentOnly`, since what it says is not in the entry.

A sender's text that Purview wrote as markup of the template's own form could not be told from
the template. The parts of a message (author, recipients, content) are therefore read once each,
and a second one stays in the body and counts the file under `ContentNotUnderstood`. Who sent a
message, and to whom, is what the file says.

The class is the row's. `--subject-regex` is asked of the file's row, so the messages of one file
are kept or left out together: the title is the first message's, a later message has none of its
own, and to keep every later message would return most transcripts for any pattern. `--class` and
`--workload` are the same for a whole file too, and a file that one of the three leaves out is not
read. A message that cannot be read is written whatever `--since`, `--until` and the sender
filters say. `--match`
finds a word in one message. The other filters are asked of each message, by its own date and author; the
row's are the first message's, and its sender stands for an author given by name alone. A later
message whose author has no address passes `--sender` and `--sender-domain`, since who sent it is
not known. `--thread-dedup` never drops a message. `--match` looks at the
author, recipients, body, links, the names and addresses of linked files (as attachments' names)
and those who reacted (the field `reactions`, an address field); the row's title only for the
first message. A message without a hit that links a file or shows a picture is `unchecked`.

A file with no message in the form known is `notUnderstood`, never an empty record. The
messages are counted by their containers before any is parsed, so one that does not have the
form known still has its `position`, as a record with `error` `transcriptUnreadable` that counts
under `ItemsFailed`, and `messages` counts it. Text in the file outside every container, other
than its title, a picture there, or a card that cannot be read, counts the file under
`ContentNotUnderstood`, and its messages are still written. The HTML, at most 8 MiB of it,
is read in one pass over its tags (`src/export/transcript.rs`), never run, and nothing it links to is fetched. Fragments and
pictures are the parts of messages the export split off; whether a transcript in the same
export repeats them is not known, so they are counted and named by position.

**Several exports.** `--report` may be given more than once, with the parts of each export.
A part is matched to its report by name; one name in two exports or two reports, and one report
given twice, are refused.

`--dedup`, of `export read`, writes a message once for the whole run when a copy is shown to be
the same: the Internet message ID, the class, the people, the subject, the conversation topic
and the time sent; the
body as the message holds it, HTML and text, before it is converted, redacted or cut, and read
for this even under `--body none`; and for each attachment its name, declared type and the SHA-256 of its
content, an attached message compared the same way at every level. Names and sizes alone would
let two different files of one size pass as one, and converted text would let two links pass as
one. A copy is written too when it differs, such as the sender's own with its Bcc; when it has no
Internet message ID; when it or an attachment of it could not be read whole; when it has no row
in the report given, or lacks an attachment its row gives it; and when its match fields differ. Transcript messages are never dropped, by
`--dedup` or by `--thread-dedup`: they have no identifier of their own, and an ID on the file's row
is the file's.

Not compared are the time received and the transport headers, which are each mailbox's own.
A message is not compared when a property of it is an error in place of a value (Docs:
`PT_ERROR`), is listed twice, or in a `.msg` is not of the size or type listed; when a `.msg` does
not hold as many recipients and attachments as it says; or when its RTF body cannot be decoded.

Each message written has `heldIn`: itself first, and for each copy its `part`, `entry`, `item`, `folder` and
`locationId`, the last `null` when its row does not settle it. `heldIn` is `null` without
the flag, and in the record of a transcript message, a document, an entry not understood or a row not exported. The run reads the items twice, as `--thread-dedup` does: the first pass keeps one SHA-256
per item, and the places of the copies of items that repeat. Should the second pass not meet
the same items, each with the same error or none, or should a zip have been written to
meanwhile, the run stops with exit 1, and what it wrote is not to be used: a record is written
before the copies it names are read again. One record names at most 1,000 places, so that its
size is bounded; the next copy is written, and names those after it. `--json`'s limit of
10,000 counts the records written, so a run can pass it with `--dedup` that would not without. `--dedup` and `--thread-dedup`
exclude each other. The summary counts the copies left out and the messages that could not
be compared. Reading attachments' content costs time, so only `--dedup` does it.
`export index` takes several reports too, and has no `--dedup`.

**Making such an export.** `export create` gains `--html-transcripts`, `--cloud-attachments`,
`--folder-paths`, `--condense-paths`, `--friendly-names` and `--split-by-location`, which add
`htmlTranscripts`, `cloudAttachments`, `includeFolderAndPath`, `condensePaths`,
`friendlyName` and `splitSource` to `additionalOptions` (Docs). Without them the body is byte
for byte as before. What Graph makes of them is Not checked until the live check of PR 9.15; they
are built before it, an exception to "only as each is observed" (section 3.5), because the check
needs them. Until it passes, an export with any of them downloads its report part only, through
the gate of `--format pst`, whatever its format, so `--max-items` and `--max-size` are refused
with them before sign-in. The plan lists the options asked for as Not checked. Any of them may go
with any other: Graph's reference gives no condition between them (Docs). The echo
check is the one of section 3.5 (`action::ExportEcho`), which knows these values already:
`additionalOptions` is `verified` as sent, or with its one hidden value read back as
`unknownFutureValue` or left out; `unverified` when that stands for two or more hidden values
sent, or all of them are left out; and `mismatch` for anything else. `unverified` and `mismatch`
keep the report-only gate after the live check passes too.
Linked files are not in Graph's estimate, so with `--cloud-attachments` the plan
says that the size compared with `max_export_size` leaves them out, and that one user's exports
came out 1.2 to 2.5 times their estimate (issue #15).
Graph's reference lists no option to decrypt (Docs); the exports seen had it off (Observed).

**What the tool does not do.** It makes no decision on relevance, exemption or redaction.

---

## 5. Authentication and configuration

### 5.1 Tokens

- One public-client app registration in the user's tenant, with no secret.
- **Graph sign-in scopes:** `https://graph.microsoft.com/eDiscovery.ReadWrite.All
  offline_access openid profile`. With `--read-only`, `eDiscovery.Read.All` replaces the
  first. The observed consent used the read-write set (Observed). PR 1.4 checks live that a
  read-only session can list and get; it does not establish whether actions work under it.
- **Download token:** a refresh-token grant for
  `b26e684c-5068-4120-a679-64a5d2c909d9/.default`. The prototype requested `.default`
  (Prototype), and a download with the resulting token succeeded (Observed).
- **Account:** from the id token, `preferred_username`, else `upn`, else `email`, lowercased
  as the account key. `tid`, `oid` and `name` (as `display_name`, when present) are
  recorded. With none of the three claims, the error
  is `NoAccountClaim`. The id token comes straight from the token endpoint over TLS
  (Transport Layer Security) and is used only to label the account, so its signature is not
  verified.

**Stored credential.** One credential-store item per account, holding JSON:

```json
{"version":1,"email":"alex@contoso.example","tid":"<tenant-id>","oid":"<object-id>",
 "client_id":"<application-client-id>","tenant_id":"<tenant-id>","refresh_token":"…",
 "graph":{"access_token":"…","expires_at":"…","scope":"…"},
 "download":{"access_token":"…","expires_at":"…","scope":"…"},
 "access":"read-write","sign_in":"<random id>"}
```

`download` may be absent. `tid` and `oid` are the id token's claims for the identity the
tokens belong to: they bind the account key to one principal. `client_id` and `tenant_id`
name the app registration and tenant that issued the tokens. Every refresh and redemption uses the registration recorded here,
never one from `config.json` or the account file, so tokens and registration cannot come
apart. A stored credential without any of these four, or with a registration that is not GUIDs,
is treated as needing sign-in (`auth login` again), not as matching. A sign-in whose id
token lacks `tid` or `oid` stores nothing. `auth refresh` also refuses, before any
request, when the credential's `tid` and `oid` differ from the selected account file's. If the account file or `config.json`
names a different registration, a sign-in stopped part way: `auth refresh` refuses with a
"sign in again" error and sends nothing. The service name is `purview`, the key `purview:token:<email>`,
the macOS label `purview — <email>`, and the description `Microsoft Purview eDiscovery
token`. Windows chunking and Linux keyutils behave as in `entra`. The credential store is the
only place a token is ever persisted.

`access` records how the account signed in: `read-write`, or `read-only` after `auth login
--read-only` (from PR 2.1). `sign_in` is a random id made at each sign-in, which refreshes
keep. A refresh stores its tokens only over a credential of the same principal and
registration from the same sign-in, so a session that another `auth login` replaced while it
ran (with another access, scope or registration) cannot write its older credential back; it
stops and asks for the command to be run again. Two commands of one sign-in still refresh
side by side. A
refreshed token that does not last as long as the request needs (five minutes before a POST)
is stored but not used. A credential without it, as v0.1 stored, or
with any other value, is read and refreshed as before but counts as neither.

**Read-only sessions.** The stored scope cannot tell: a `--read-only` sign-in was granted
`eDiscovery.ReadWrite.All` too, because the identity platform grants every consented
permission (Observed, PR 1.4). So a write needs `access` to be `read-write`, and the stored
Graph scope to hold `eDiscovery.ReadWrite.All`; otherwise it
fails before any network call with `ReadOnlySession`, whose message says whether the
sign-in was read-only or predates the record. Signing in again records it. Whether the service would
accept actions under `eDiscovery.Read.All` is unknown and is not tested: the tool refuses
them anyway. Read-only sessions are documented as able to read and download only (download
itself is checked in PR 1.5).

### 5.2 App registration (`docs/auth.md`)

For read/write registrations the script includes delegated `User.Read.All` and
`GroupMember.Read.All` in required resource access and every Graph grant. Only write
commands resolve named sources. A read-only registration omits both directory permissions.
`GroupMember.Read.All` also allows reading group memberships, which the tool never does;
`docs/auth.md`, "Directory permissions", says what it allows, what the tool reads with it,
and that with `Group.ReadBasic.All` alone the two reads returned an empty
`resourceProvisioningOptions` for a known team (Observed), so that permission cannot
support the team check (Derived).

Each item below carries its own label. The notes record steps 1 to 4 as carried out once by
hand in the observed tenant. They do not record a Purview role assignment step, or the
OpenID Connect scopes as separate entries in `requiredResourceAccess`.

1. **Purview eDiscovery service principal.** The tenant may not have one; the observed
   tenant did not. `az ad sp create --id b26e684c-5068-4120-a679-64a5d2c909d9` creates it as
   `MicrosoftPurviewEDiscovery`. It exposes the delegated scope `eDiscovery.Download.Read`
   (`c78f9c7e-bb5c-4125-b69a-5594d2f4ffc2`, admin type) and an application role of the same
   name, which `purview` does not use (Observed).
2. **Application.**
   - `signInAudience: AzureADMyOrg`, `isFallbackPublicClient: true` (Observed).
   - Public-client redirect `http://localhost/callback` (Observed). `--browser` works with
     `http://localhost:<port>/callback` on this registration (Observed in the PR 1.2 live
     check).
   - No credentials (Observed).
   - `requiredResourceAccess`:
     - Graph `eDiscovery.ReadWrite.All` (`acb8f680-0834-4146-b69e-4ab1b39745ad`) (Observed).
     - Or Graph `eDiscovery.Read.All` (`99201db3-7652-4d5a-809a-bdb94f85fe3c`). Its id is
       from the notes; its use here is an Assumption.
     - `offline_access`, `openid` and `profile`: listing them here is an Assumption. The
       notes record them only on the consent grant (step 4).
     - The eDiscovery scope from step 1 (Observed).
   - A Graph `POST /applications` does not add the caller as owner (Observed); add owners
     explicitly.
3. **Service principal for the app,** with `appRoleAssignmentRequired: true`. Assign users
   with the default role `00000000-0000-0000-0000-000000000000` (Observed).
4. **Consent.**
   - *Per user (Observed):* one `oauth2PermissionGrant` per resource with
     `consentType: Principal`: Graph with `eDiscovery.ReadWrite.All offline_access openid
     profile`, the eDiscovery service principal with `eDiscovery.Download.Read`. A per-user
     grant takes a user, not a group (Docs).
   - *Tenant-wide (Docs, not observed):* `AllPrincipals`, with assignment deciding who may
     sign in.
5. **Purview role:** membership of the eDiscovery Manager or eDiscovery Administrator role
   group, assigned in the Purview portal (Docs). The notes record only that the observed
   account was an eDiscovery Administrator (Observed).
6. **Sign in:** `purview auth login --client-id <application-client-id> --tenant-id
   <tenant-id>`.

**`contrib/create-purview-app.sh`.** It automates steps 1 to 4 under its own safety
contract.

- **Dry run by default.** Without `--apply`, it runs only read-only `az` calls and prints a
  plan:
  - the target tenant (from `az account show`, which must equal `TENANT_ID`);
  - whether it will create an app or update `CLIENT_ID`;
  - the service principals it will create;
  - the full `requiredResourceAccess`;
  - each assignee, resolved to object id and user principal name (UPN);
  - **effective assignment state:** `appRoleAssignmentRequired` and who may sign in;
  - **consent,** shown separately: type and scopes per resource.

  It then exits 0. The script never prompts, so it can run in sessions without a terminal.
- **`--apply`** carries out the plan in order:
  - **Each mutation is sent once.** Nothing is retried automatically.
  - **Readiness is polled with reads.** After creating a service principal, the script
    polls `az ad sp show` (a read) every 5 s for up to 60 s until the object is visible.
    Only then does it send the next mutation.
  - **Unclear outcomes are read back.** If a mutation's outcome is unclear (timeout,
    throttling, a 5xx, or a non-zero exit without a definite error), the script reads back
    the intended object or grant. It reports whether that object exists, then stops with a
    non-zero exit and names the step. Running it again is then safe, because each step first
    reads the current state and skips what already matches.
- **Two assignment branches,** chosen explicitly:
  - **Restricted (default).** `ASSIGN_USERS` (users) or `GROUP_OBJECT_ID` must be set, and
    `appRoleAssignmentRequired` is `true`. `CONSENT=principal` (the default) accepts only
    `ASSIGN_USERS`. With `GROUP_OBJECT_ID` it refuses and names `CONSENT=tenant` or
    `ASSIGN_USERS`.
  - **All users.** `ALLOW_ALL_TENANT_USERS=1` sets `appRoleAssignmentRequired: false`. It
    requires `CONSENT=tenant` and no assignment variables. The plan states that every user in
    the tenant can sign in through the app. This is the exception that `entra`'s setup
    script also makes.
- **Variables:** `TENANT_ID`, `CLIENT_ID`, `APP_NAME` (default `Purview CLI (eDiscovery)`),
  `ASSIGN_USERS`, `GROUP_OBJECT_ID`, `READ_ONLY=1`, `CONSENT=principal|tenant`,
  `ALLOW_ALL_TENANT_USERS`.
- **Testing:** CI runs the script with a fake `az` on `PATH` that records its arguments and
  can be scripted to time out or throttle. Assertions:
  - a dry run issues no `create`, `update`, `delete`, `add` or `grant` subcommand;
  - a timeout or throttle on a mutation produces exactly one call of that mutation, followed
    by a read-back;
  - `GROUP_OBJECT_ID` with principal consent is refused;
  - both branches, restricted and all users, produce the expected plans and calls.

### 5.3 Config location

`config.json` lives under `dirs::config_dir()/purview/`, overridable with
`PURVIEW_CONFIG_DIR`. Account files are `accounts/<email>.json`, holding
`{email, upn, oid, display_name, tenant_id, client_id, login_time}`. The account file is for
display and account selection (`tenant_id` is the id token's `tid`, and `oid` binds
`--account` at sign-in); `config.json` `clients` only says which registration to offer at
the next sign-in. Neither chooses the registration a refresh uses (section 5.1).

After the ownership check below, `auth login` stores a sign-in in this order: the
credential, replaced in place under its
key (the old item is not deleted first, so a macOS keychain item keeps its access list);
then the account file; then `config.json`. If the store refuses the first write
outright, the earlier sign-in is left as it was. A failure the store reports after the write
took effect (a macOS label failure, a Windows clean-up failure) can leave the new credential
in place: on a first sign-in it is swept (below); on a later sign-in the account file still
names the earlier sign-in, and `auth refresh` refuses the mismatch. A failure at the account file on a first sign-in removes the new
credential again; on a later sign-in it leaves an account file that may name the old
registration, which `auth refresh` detects. A failure at `config.json` leaves a working
account whose stale registration, if it differs, `auth refresh` also detects.

**An account key belongs to one principal.** Before any write, `auth login` refuses when
the destination key already has an account file, or a credential, that records a different
`tid` or `oid` from the sign-in's. This covers an address reassigned to another person and a
rename onto a key another stored account holds; both accounts' files and credentials stay
as they were. `auth logout --account <key>` frees the key, after which the new identity can
sign in under it. A rename onto a free key is stored under the new key; the old key's
entries stay until they are logged out.

If a first sign-in fails at the credential or the account file, `auth login` sweeps the key:
the primary entry and, in the Windows chunked layout, every chunk in both slots, whether or not
a header was written. If that sweep fails, the error names `auth logout --account <key>`.
`auth logout --account <key>` acts on that exact key when an account file or any store entry
exists under it, before any `upn` matching, and removes the entry without parsing it, so a
damaged credential or headerless chunks can always be removed.

An unreadable, damaged or partly recorded destination counts as owned: an account file that
cannot be read or lacks `tid` or `oid`, or a credential that cannot be read or records only one
of them. `auth login` then refuses and names `auth logout --account <key>`. The exception is a
damaged or partly recorded credential under a key whose account file is readable and records
the sign-in's own `tid` and `oid`: the sign-in replaces (repairs) it. Each id is compared on
its own.

`auth login` (from the ownership check to its last write or rollback), `auth logout` and each
refresh commit hold a per-account lock file under the local data directory, taken with the
same file lock the credential store uses on Windows, so two processes cannot interleave on one
key. Before committing a rotation, a refresh checks under that lock that the key still holds a
credential of the same principal and registration.

When `--account` (or `PURVIEW_ACCOUNT`) names a stored account, the sign-in must return
that account's recorded `tid` and `oid`; otherwise the returned account key or `upn` must
equal the name given, ignoring case. On a mismatch nothing is written. Symlinks are refused, modes are 0600
and 0700, and writes are atomic, as in `entra`.

- On Windows there are no modes. The configuration lives under the user's profile and relies on
  that directory's default access control list (ACL); the tool sets no ACL of its own. Any
  reparse point (a symlink or a junction) is refused as the configuration directory, the
  accounts directory or `config.json`.
- Keys the running release does not read are kept when the file is saved.
- `config.json` never holds a secret. Saving refuses any value the Redactor recognises
  (section 6.8).

### 5.4 Data directory

Downloads go to `dirs::data_local_dir()/purview/cases/<case-id>/<operation-id>/` (mode 0700),
unless `--out` or `defaults.data_dir` says otherwise. `defaults.data_dir` replaces the root
(`<data_dir>/cases/<case-id>/<operation-id>/`); `--out` is the directory itself. A missing
directory is created with mode 0700; an existing one keeps its mode, and a link is refused. That directory is outside any
repository on purpose. Every command that writes a file prints its full path.

### 5.5 Settings

```json
{
  "default_account": "alex@contoso.example",
  "clients": { "alex@contoso.example": { "client_id": "<application-client-id>", "tenant_id": "<tenant-id>" } },
  "defaults": { "data_dir": null, "top": 20 },
  "naming": {
    "case_name": "Records research - {topic} {yyyy_mm}",
    "case_description": "Requested by {requester}. Searches made by purview-cli, with no custodians or holds. {marker}",
    "search_description": "{query_summary} {marker}",
    "export_name": "{action} {utc_date} {utc_hhmm}Z",
    "marker": "[created-by:purview-cli]"
  },
  "guard": { "specific_terms": [], "generic_terms": [] },
  "identity": { "internal_domains": [], "domain_aliases": {} },
  "download": { "max_size": "64GiB", "max_unknown_size": "1GiB" },
  "limits": { "report_zip_entries": 1000, "export_zip_entries": 1000000, "csv_max_record_bytes": "64MiB" },
  "volume": { "warn_hits": 5000, "warn_hits_per_location": 1000, "warn_location_share": 50,
              "warn_location_share_min_hits": 100, "max_export_size": "10GiB",
              "export_items_per_estimated_item": 10, "size_factor_teams_context": 4 }
}
```

An object or value given as `null` means unset, as if it were missing; any other value of
the wrong type is an error. `guard.specific_terms` and `guard.generic_terms` are lists of
non-blank strings. `identity.internal_domains` is a list of domain names and
`identity.domain_aliases` an object from domain name to domain name; a domain name is
trimmed, then non-blank with no `@`, space or control character, and is compared
lowercased.
`defaults.top` is a whole number above zero (settled in PR 3.2).

Template variables:

| Variable | Value |
|---|---|
| `{topic}` | `--topic` |
| `{requester}` | `--requester`, or `{user}` when absent |
| `{user}` | the signed-in account |
| `{query_summary}` | the KQL on one line, whole up to 200 characters; a longer query is cut at the last space that leaves room for ` …`, which marks the cut (on a character boundary when there is no space) |
| `{yyyy_mm}` | e.g. `2026-11` |
| `{utc_date}`, `{utc_hhmm}` | e.g. `2026-03-14`, `0930` |
| `{action}` | `estimate`, `report` or `export` |
| `{marker}` | `naming.marker` |

An unknown variable, or a `{` or `}` outside one, is an error when a write command reads
the configuration, before sign-in. A template that uses a variable with no value for that
name (`{topic}` in `export_name`, say) is an error when it is rendered. Where an empty value
leaves a space on both sides, one is dropped; other spaces are kept.

`export_name` uses UTC because the service builds the zip file name from the display name.
In the prototype the caller's local time ended up in that file name (Observed).

**Hold templates (built in PR 8.2).** Two keys join `naming`:

```json
"hold_name": "Hold {case_short} {utc_date} {utc_hhmm}Z",
"hold_description": "Preservation hold placed by purview-cli. Requested by {requester}. {marker}"
```

- `{case_short}` is new: the first eight hexadecimal digits of the case id. A hold name must
  be unique in the organisation (Docs, "Create holds in eDiscovery"), and the tool can list
  only one case's holds, so the default name carries the case and the time (Derived). A
  name made from `--name` or another template may collide with a hold in another case;
  Graph answers that with 409 `Conflict` (Observed, PR 8.0d), which `hold create` reports
  as `HoldNameInUse`. A definitive refusal (a 4xx other than 408 and
  429) creates nothing; a 408 or 429 is an unclear outcome (section 4.3).
- `{requester}` and `{user}` take the values they take for a case, from `--requester`.
  `{topic}`, `{query_summary}` and `{action}` have no value for a hold, so `check` refuses a
  hold template that uses them, before sign-in (section 3.5, `hold create`).
- The case's name is not offered as a variable: it is tenant text, and a hold's name is
  shown in the tenant's hold reporting (Docs).
- `naming.marker` is added to the description when it is not there, as for a case and a
  search, then the hold's intended list (section 3.5, `hold create`). The marker tells a
  reader which holds the tool placed; no hold command depends on it.

---

## 6. Safety design

### 6.1 What changes what

| Command | Kind | What it changes |
|---|---|---|
| `case create` | create | A new case, visible to eDiscovery administrators |
| `search create` | create | A search in the case. Nothing runs until an action is posted (Observed) |
| `estimate` | action | Runs the search over every mailbox; adds an operation and a report file to the case |
| `report` | action | As above, and collects item metadata into a report |
| `export create` | action | As above, and collects item **content** into packages |
| `case close` | state | Moves the case to `closing`, then `closed` |
| `contrib/create-purview-app.sh --apply` | tenant directory | Creates or updates directory objects, assignments and consent grants (section 5.2) |

Built in PR 8.2 (section 6.10; sites, OneDrives and teams ahead of PR 8.0b and 8.0c):
`hold create` (create) places a hold policy and adds its sources; `hold source add` (create) adds one listed source to it. Built in
PR 8.3: `hold release` (state) deletes the policy, which releases every source
in it.

Built in PR 10.2 (phase 10, section 3.5): `review-set create` (create) adds an empty
review set, which cannot be deleted (Docs); `review-set add` (action) copies a search's
results into it, which cannot be removed (Docs). Built in PR 10.3: `review-set export`
(action) collects its content into packages.

**What the tenant records.** The tool reads no audit log. Microsoft documents eDiscovery
activity performed in the Purview portal as going to the tenant-wide Microsoft 365 unified
audit log, not to a log inside the case (Docs).

- **Changes.** Microsoft's audit activity list names an operation for creating a case
  (`CaseAdded`), creating a search (`PurviewSearchAdded`), running statistics
  (`PurviewSearchStatisticsJobSubmitted`), exporting from a search
  (`PurviewSearchExportJobSubmitted`) and closing a case (`CaseClosed`) (Docs). It lists no
  separate operation for submitting an item report (Docs); whether `report` produces the
  export operation is not known. That a request sent through Graph is recorded under the
  signed-in account, as one made in the portal is, is an Assumption: no audit record of
  this tool's requests has been read.
- **Reads.** The list names operations for viewing a case, a search and statistics results
  (`CaseViewed`, `PurviewSearchViewed`, `StatisticsResultsViewed`) (Docs). Whether the
  tool's `GET`s produce them is not known.
- **Downloads.** The list names no operation for downloading an export or report file
  (Docs). So any command that fetches a file (`download`, `estimate`, `report`,
  `export create` and `operation get --check`) is assumed to leave no audit record of who
  fetched it (Assumption). The tool's own records of a download are the `manifest.json` in
  the download directory and, only under `--trace DIR`, one file per download request in
  `DIR` (section 4.9). Both are local to the machine that made the download.

### 6.2 Plan, approve, send

- **Preflight.** Each write runs a fixed list of read-only preflight requests, named per
  command in section 3.5. These resolve names, check for duplicates, fetch the search, check
  holds and list active operations. `--dry-run` runs them too, so the plan predicts what
  `--yes` would do.
  A case or search given by name is resolved quietly (`resolve_case_quietly`,
  `resolve_search_quietly`): the plan's preflight says it was matched by its display name
  (`case <id>: active, matched by its display name`, or `<case|search> <id>: matched by its
  display name`), and no notice of the match is written to stderr, before or after the send.
  Other stderr output, such as the progress lines of a wait or a retry, is unchanged.
- **What may be sent before approval.**
  - To the Purview Graph origin: only these `GET`s, and no other method.
  - To the identity provider: token exchanges are allowed (a refresh of an expired token is
    a `POST` to the token endpoint). They change no tenant state.
  - Nothing else.
- **What runs offline, before sign-in,** in this order (settled in PR 2.2): argument
  validation, including building the KQL from the query flags; `--no-write`; `--select`
  validation (a write has no columns, so any `--select` is refused); `config.json`'s
  `naming` templates and `guard` lists, which `WriteCommand::check` receives as
  `WriteSettings`; then `check`, which runs the KQL guard for a query supplied on the command
  line. Then the read-only check (section 5.1), still before any network call. The KQL of an
  existing search can only be checked after the preflight `GET` that fetches it.
- **`WritePlan`** holds:
  - the account and tenant;
  - the `WriteRoute`;
  - the body, serialised once to bytes;
  - a SHA-256 digest of method, path and body;
  - effects as plain sentences ("Creates a search over all tenant mailboxes. Places no
    hold.");
  - warnings and the preflight results.
- **Approval:**
  - `--dry-run`: print, exit 0.
  - Interactive (stdin and stderr are terminals), no `--yes` and no `--no-input`: print the
    plan on stderr, then `Apply? [y/N]`; only `y` or `yes`, in any case, approves, and
    anything else, end of input included, is `Declined` (exit 3). This holds under `--json`
    too: the prompt is on stderr and the document on stdout. For `case close` (PR 2.7),
    `hold create` and `hold source add` (PR 8.2), the prompt asks for the case name
    instead.
  - `--yes`: approve.
  - Non-interactive or `--no-input` without `--yes`: exit 3.
  - `--expect-digest <sha256>` on every write command (#82; `report` and `export create`
    first, the other five after field use found an agent passing it to `estimate`): the value is 64
    hexadecimal characters, with or without `sha256:` before them, checked before sign-in.
    When the plan's digest differs, nothing is sent and no one is asked: exit 3 with
    `DigestMismatch` and the plan, under `--yes` too. `--dry-run` still wins: it prints the
    plan, with a warning that a run would send nothing, and exits 0. The preflight reads
    still run. On a run that is not a dry run, a blocked plan is refused first, with its
    own error. For `report` and `export create`, whose default `naming.export_name` holds the
    time, and for `hold create`, whose default `naming.hold_name` does, the human plan of a run without the flag prints, on the line after its digest, the
    `--name` and `--expect-digest` to give a later run (the name only when it is letters,
    digits, spaces and `.`, `_`, `:` or `-`; a run given `--name` is shown the digest
    option alone); the JSON plan has no key for it.
    A name or description rendered from a `naming` template with a date or time variable
    (the default case name holds `{yyyy_mm}`) changes the plan when that value does.
    For an action on an existing search the digest does not cover the search's query, which
    the recheck reads before the send; `search create` hashes the query in its body.
- **`ApprovedWrite`** can only be built by `safety::approve(plan, Approval)`, which only
  `safety::decide` calls, and only the write runner in `cli` calls `decide` and
  `GraphClient::send_write` (a source scan checks both). `send_write` takes it by value, so
  one approval sends once, and sends exactly the stored method, path and bytes. No other
  code path can send a non-`GET` request. A command's preflight, reconciliation and result
  reading get the Graph client, the signed-in account and a log, never the terminal state,
  the approval input or the prompt. The runner also refuses a plan that names another
  account or tenant than the signed-in one. The human plan shows the preflight results, and
  goes through the same URL and secret redaction as JSON.
- **Testing.** Each wiremock origin records every request. For each write, tests assert:
  - no non-`GET` request reaches the Graph origin before approval, and exactly one after it;
  - a dry run that starts with an expired token makes one token-endpoint refresh and still
    sends no Graph write;
  - a saved search with a generic query is refused only after its preflight `GET`, with no
    write.

JSON for a write follows section 3.3. `plan` is `{"command", "account", "tenant", "method",
"path", "body", "digest", "effects", "warnings", "preflight"}`. Exit 0 wraps
`{"applied", "plan", "result"}` in the `results` envelope; exit 3 uses the unwrapped error
shape.

**One approval for an ordered series** (phase 7, PR 7.1). A search with sources was the
first plan that holds several requests, decided with the design on 30 November 2026;
`hold create` (PR 8.2) is the second, the create and then one `AddHoldUserSource` per
mailbox (a person's or a team's) and one `AddHoldSiteSource` per OneDrive or site, in the
hold list's order (`WritePlan::create_hold`).

- **Plan.** `WritePlan::with_sources` turns a search create into an ordered list: the
  create POST, then one `AddSource` POST per source in order of people's mailboxes, team
  mailboxes, OneDrives and sites. JSON `plan` gains `requests`, a list of
  `{"method", "path", "body"}` in send order, where a source request's `path` holds the
  literal placeholder `{search}` in the search-id segment; `method`, `path` and `body` keep
  describing the first request. The human plan lists every request after the first's body.
- **Digest.** SHA-256 over every request in order, each as its method, path template and
  body bytes, each field preceded by its length as eight bytes, big-endian, so no two series
  share an encoding (`safety::series_digest`). A single request keeps the digest of
  section 6.2 above.
- **Binding.** `ApprovedWrite::split_series` yields the create, which carries the whole
  plan, and a `PendingSources` that is not `Clone`; a second split yields none.
  `PendingSources::bind_sources`, which only the write runner calls (a source scan checks it), takes the create's own answer and binds `{search}` to its `id`,
  which must parse as a `SearchId`; only that typed path segment can be bound. A create that answers
  without a usable id stops the series before any source request, exits 4, and never binds
  a search found by name.
- **Sending.** The runner sends the create and then each bound source request from its one
  `send_write` call site, in one loop, so `tests/write_allow_list.rs` keeps its rule of a
  single call site and the runner keeps the plan for the result. Each request is sent once
  and never again, each with a token valid for at least five minutes when it is sent. An
  unclear create is reconciled as any `search create` is.
- **Stopping part way.** When a source request is refused (a 4xx other than 408 and 429,
  section 4.3), has an unclear outcome,
  or cannot get a token or a connection, nothing more is sent. The command reads the
  search's sources back and exits 4 with one entry per intended source: what this run did
  with it (`sent`, `refused` with Graph's code and status, `unclear`, `not sent`), and what a
  complete read showed (`present`, `absent`, or `unread` when the read failed, did not reach
  its last page, or no search id was known). A source refused as a duplicate is `present`
  when the read shows it, and still a reason, because the series stopped there. Sources the
  read shows that the list does not hold, or that are on hold, are reasons too.
- **Finishing.** `search source add` (section 3.5) sends a source again only when a
  complete read shows it absent. Graph refused a duplicate `userSource` per source type
  (`docs/api-notes.md`, PR 7.0), and a duplicate `siteSource` for a SharePoint site, with
  or without a trailing slash, with 400 (Observed; `docs/api-notes.md`, "PR 7.1: acceptance
  leftovers"). A duplicate OneDrive source is not yet observed.
- Until every intended source is present the search is incomplete, and with no mailbox
  source yet it still searches every mailbox. The action preflight refuses it either way
  (section 6.4).

Built in PR 8.2: `hold create` is the second plan with a series: the create
`POST …/legalHolds`, then one `AddHoldUserSource` or `AddHoldSiteSource` per source, in the
same order, with the literal `{hold}` in the policy-id segment of each source path. The
digest, the single call site and the stopping rules are the ones above, with one
exception: the search-only rule that a source on hold is a reason does not apply, since a
hold source's `holdStatus` of `applied` or `applying` is the success a hold series seeks; a
source the hold list does not hold is still a reason. The series code,
written for searches, becomes typed by entry:

- each pending entry is a `SeriesEntry { route: WriteRoute, body }`, its route one of the
  source routes, never chosen by text, so a search's `AddSource` and a hold's two source
  routes cannot be mixed in one plan (a constructor per kind of series);
- the bound id is typed, `Bound::Search(SearchId)` or `Bound::Hold(HoldId)`, and
  `bind_sources` accepts only the kind its plan names, taken only from the create's own
  answer;
- the outcomes are route-specific: `SeriesOutcome` (`created`, a `Bound` or an `Unbound` reason, and `sends`) names the
  created object by kind, and a hold's read-back uses the hold source lists and the
  effective-scope fields of section 3.5, not `additionalSources`;
- the runner's suppression of Graph's error text, which can echo an address
  (`without_graph_text` in `cli.rs`, today applied when the route is `AddSource` or the
  plan has a series), covers `CreateHold` with sources, `AddHoldUserSource` and
  `AddHoldSiteSource` too.

`hold release` is a single request with no body. Its digest covers method, path, an empty
body and the subject read: the one field set of section 3.5 ("The subject of a hold
write"), tagged `purview-hold-subject-v1` so that it cannot equal a series digest, and computed by
`WritePlan::release_hold` from the subject it is given. An `--expect-digest` thus binds the hold someone saw, not only
its id; `status`, `errors` and `holdStatus` are shown in the plan and left out. Its plan is marked `requires_digest`: an
effective `--yes` approves it only when `--expect-digest` matches.

### 6.3 Guard against generic tenant-wide searches

A tenant-wide search on a common word reads a large amount of unrelated mail and chat. The
rule:

> Every branch of the query that can match a message must be narrowed. A branch is narrowed
> by a positive specific term, or by a positive `participants:` restriction on a full
> address.

`--allow-generic --reason TEXT` overrides a "not narrowed" verdict, and the reason must not
be blank. It never overrides a parse error. The guard catches mistakes. It is not a security
control: anyone with the Purview role can use the portal.

**Supported subset.** The lexer and a recursive-descent parser accept exactly this grammar
(EBNF, Extended Backus–Naur Form). Everything else is `KqlNotUnderstood`, with the position
and the token:

```text
query      = or_expr EOF
or_expr    = and_expr { "OR" and_expr }
and_expr   = unary { "AND" unary }
unary      = "NOT" unary | primary
primary    = "(" or_expr ")" | near | restriction | phrase | word
near       = operand "NEAR(n=" N ")" operand          (no spaces; N from 1 to 50)
operand    = phrase | word                             (a word without *)
restriction= addr_prop ":" ( address | '"' address '"' )
           | "subject" ":" ( phrase | word )
           | "kind" ":" ( "email" | "microsoftteams" | "im" )
           | "itemclass" ":" ( class | '"' class '"' )
           | ( "sent" | "date" ) ( ">=" | "<=" ) date
addr_prop  = "participants" | "from" | "to" | "cc" | "bcc"
phrase     = '"' { any char except '"' } '"'      (non-empty, no wildcard)
word       = letter-or-digit start, then letters, digits, - _ . / @ ; optional single trailing *
date       = YYYY-MM-DD
class      = "IPM.SkypeTeams.Message.Copilot*"
```

- `AND`, `OR` and `NOT` must be upper case.
- `itemclass:` takes one value, `IPM.SkypeTeams.Message.Copilot*`, in any case, unquoted or in quotes:
  the classes of Microsoft 365 Copilot conversations as a prefix search (Docs for the
  property, the prefix search, the negation and the classes; that the restriction changes what
  a search collects is not yet Observed, #34, `docs/api-notes.md`). It never narrows a query,
  and a plan says what the query asks for, never that the items are left out.
- `ONEAR` is refused in any case (not yet checked against the service), `NEAR` in any
  form but `NEAR(n=N)`, and `and`, `or` and `not` in any case but upper, when unquoted,
  because KQL might read them as operators. As an unquoted `subject:` value, all five
  are refused.
- `NEAR(n=N)` (settled in the NEAR PR, #127, after its live check, `docs/api-notes.md`,
  "Issue 127"): upper case, the distance written straight after it as `(n=N)` with no
  spaces, `N` a whole number from 1 to 50 with no leading zero, read as ASCII digits; a
  refusal never repeats what the parentheses held, and the lexer passes over them so
  that a refused `NEAR(…)` or `ONEAR(…)` is one construct. Each operand is a word
  without `*` or a quoted phrase, never a restriction, a group or a `NOT` (the live check
  used two quoted terms; that a word written without quotes, or a phrase of several
  words, behaves the same is an Assumption, and a prefix is refused as Not checked). A
  pair stands alone: it is the whole query or the whole of a group, so `(a
  NEAR(n=3) b) AND c` and `NOT (a NEAR(n=3) b)` are read and `a NEAR(n=3) b AND c`, `c
  OR a NEAR(n=3) b` and `NOT a NEAR(n=3) b` are refused, because how KQL orders `NEAR`
  against `AND`, `OR` and `NOT` is Not checked; that a pair in parentheses of its own
  joined to the rest of a query reads as written is an Assumption. A chain, `a NEAR(n=3) b NEAR(n=3) c`, is
  refused. Every rule of the guard (the verdict, the participants warning, the end-date
  and Teams predicates, `--match-query`'s terms) reads a pair as the `AND` of its two
  operands: in the live check it counted less than that `AND` counted (Observed, one
  mailbox), so it matched a subset of it (Derived), and a pair cannot match an item that
  lacks either operand (Derived). A search with OneDrive, site or team sources was not
  tried with `NEAR` (Not checked); it is accepted as any named search is.
- `NEAR` is accepted only on a search with named sources: `guard::enforce` refuses a
  query holding a pair with `NearNeedsNamedSources`, naming the column of `NEAR`, for
  every override but `Override::Named`, before the verdict, so `--allow-generic` never
  admits it. That covers `search create` without `--person` or `--team`, and `estimate`,
  `report`, `export create` and `review-set add` on a search the action preflight does
  not show to be named. `hold create` refuses it with `HoldQueryRefused`: `NEAR` in a
  hold's query is Not checked, and items a hold does not keep can be deleted. The plans
  of `search create`, `estimate`, `report`, `export create` and `review-set add` give one
  line per pair, by columns and never by its words: "NEAR(n=10) at column 9: this pair
  matches only items where the operands at columns 1 and 20 are at most 10 words apart;
  how Purview counts the words is not checked, and the query is sent as written", with
  ", under NOT" after the column for a pair under an odd number of `NOT`s. The line
  describes the pair, not the query, which may match other items through another
  branch.
- Juxtaposition (two operands with no operator between them) is refused, because KQL's
  implicit operator is easy to misread.
- Refused outright: prefix `+` or `-`, `ONEAR`, `NEAR` but as above, `property:(…)`, ranges `..`,
  properties not listed above, `=`, `<`, `>`, wildcards inside a word, and `*` in an address.
- Property names are case-insensitive. Values keep their case. `kind:` values are compared
  ignoring case.
- The forms the Purview portal writes are read (Observed in portal queries, #72): `date>=`
  and `date<=`, `kind:im`, and a full address in quotes after an address property. `date`
  is its own restriction and is never rewritten as `sent`, because the portal writes it for
  its Date condition, which Microsoft describes as a message's creation date and a
  document's last-modified date (Docs, "Keyword queries and search conditions for
  eDiscovery"); that page does not document `date` as a keyword property, so whether
  `date>=` in a query narrows files is Not checked (PR 8.0b); the end-date warning counts `date<=` as it counts `sent<=` (Assumption:
  whether the two give the same hits on mail is not checked). `kind:im` is a filter like
  the other kinds and never shows that Teams messages are left out. A quoted address reads
  as the unquoted one: the text between the quotes must pass the address check whole, so a
  display name, a space or a `*` there is refused. A `*` inside a phrase stays refused,
  with a hint to write the words unquoted and joined with `AND` (what Purview matches for
  a wildcard inside a phrase is not checked).
- Every refused construct of the lexer is reported in one error, not only the first: after
  one, reading goes on after that construct's end, the next space or parenthesis outside
  quotes. One refused construct gives the message it always gave, `the query is not
  understood at column N: …`; several give `the query is not understood in K places: (1)
  column N: …; (2) column M: …`, on one line, under the same code and the same rule on
  what a reason may quote. At most 10 are listed, and the count says when there are more.
  A quote left open ends the list, because nothing after it can be read; a web address or
  a hidden character anywhere in the query is reported alone, before anything else is read. Errors of structure (a missing operator, unbalanced parentheses)
  are found only in a query with no refused construct, and still one at a time.
- An address that fails the address check below is refused as a value (`KqlNotUnderstood`),
  for every address property, so every `participants:` leaf that parses is a full address.
- A control character other than tab, line feed and carriage return, or a default-ignorable
  code point (zero-width space, bidirectional control), is refused anywhere in the query,
  and so is any control character inside a phrase: the terminal report removes them, so
  the guard must not classify text the operator cannot see. `--term` refuses them too,
  before `config.json` is read. `--since` and `--until` take exactly `YYYY-MM-DD`, as
  `sent` does.
- Tokens are separated only by ASCII space, tab, line feed and carriage return; other
  Unicode spaces are refused outside a phrase. A closing quote must be followed by a space,
  a parenthesis or the end, and a word must not be followed by a quote, so `"a"AND"b"` is
  refused. Property names and `kind:` values are folded to lower case as ASCII only.
- A web address is refused anywhere in a query, and in `--term`: `http://` or `https://` in
  any case, the same test `redact::urls_in_text` uses for every output of the tool. A URL
  can carry a signature in its query, and redacting it for display changed how the reported
  query parsed and was classified. With none in a query, `purview kql` prints the JSON
  `kql` as given (registered secrets are still redacted by every writer); the table's
  `kql:` line shows tabs, line feeds and carriage returns as spaces. Other schemes, such as
  `mailto:`, are not URLs to the redactor anywhere in the tool, and are not refused.
- Parentheses and `NOT` nest at most 64 deep, so that a hostile query cannot exhaust the
  stack.
- A refusal gives the column (characters from 1) and names the construct. It quotes the
  query only when the construct is ASCII punctuation, never a word, property name or value,
  following the rule that diagnostics do not repeat argument values or tenant text.
- The builder refuses a `"` or `*` in `--term`, a `--participant` or `--exclude-from` value
  that fails the address check, and `--since` later than `--until`, naming the flag and the
  value's position but not the value.
- The query builder emits only this subset. Its output goes through the same parser, so the
  flags and `--kql` get the same verdicts; a test runs both forms over one table of cases.

**Address check.** An address counts as narrowing only if:
- it matches
  ``^[A-Za-z0-9][A-Za-z0-9.!#$%&'+/=?^_`{|}~-]*@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$``
  (the part before `@` starts with a letter or digit, settled in PR 1.6, so that no
  restriction reads `participants://…`);
- it has no `*`;
- the part before `@` is not empty;
- with the query flags it is not quoted; in `--kql`, quotes around the whole address are
  allowed and it is checked without them.

A bare domain is refused as a value.

**Term classification** (`classify.rs`). A phrase or word is split into tokens on
whitespace. Each token is trimmed of leading and trailing `.,;:!?'"()`, then classified.
First match wins:

1. Exact, case-insensitive match of the whole phrase:
   - in `guard.generic_terms` → generic (the generic list wins over the specific list and
     over an agreed term);
   - in `guard.specific_terms` → specific;
   - given with `--agreed-term` to this command (`kql`, `search create`, `estimate`,
     `report`, `export create`) → specific. The plan lists the agreed terms, and `search
     create`, `report` and `export create` record them in the description; nothing is read
     back from Purview, so each action needs its own `--agreed-term`.
2. A token in the built-in generic list below, compared case-insensitively after trimming →
   generic.
3. A token shorter than 4 characters → generic.
4. A token of digits only, such as `2025` → generic.
5. A trailing `*`: classify the stem, and a stem shorter than 6 characters → generic.
   Rules 2 to 4 see the token with its `*`, so `a*` is decided by rule 3.
6. A token holding a letter plus a digit, or plus one of `- _ . / @ :` with a letter or
   digit on each side of it (`orders-api`, `export_bucket`, `svc2`; not `retention-`) →
   specific. KQL may read such a separator as a space (Docs), so one at the edge of a word
   is not evidence of a name.
7. A token that is not made of common English words → specific (taken for a name). It is
   split into words at anything that is not a letter, an apostrophe or a combining mark; a
   contraction or possessive loses its endings (`doesn't` is `does`), an apostrophe left inside
   splits the word again (`o'brien` is `o` and `brien`), a plural in `-s` counts as its
   singular, and accents and ligatures are folded. Each word is looked up, ignoring case, in
   two bundled lists. `src/kql/common-words.txt` is SCOWL (en-wl/wordlist, tag rel-2026.02.25)
   at size 60, American and British spellings, every entry of four letters or more (capitalised
   entries and abbreviations kept, lower-cased), made by
   `tests/scripts/common-words.py`; its licence is in NOTICE. `src/kql/workplace-words.txt`,
   kept by hand, adds workplace and IT words that SCOWL writes as two words or hyphenated
   (`onboarding`, `roadmap`, `headcount`). A `*` stem (rule 5) is common
   when a common word starts with it. This replaced, on 29 November 2026, a rule that called
   a word with mixed capitals specific: KQL ignores case, so respelling a word passed it
   (field test, Abe's decision to fix the guard offline).
8. Otherwise → generic.

**Built-in generic list** (authoritative; `src/kql/classify.rs` holds it as a constant, and
`docs/safety.md` reproduces it; a test asserts the two are identical). These are common words
that rule 6 would otherwise call specific, in trimmed lower-case form:

<!-- built-in-generic-list:start -->
```text
e-mail e-mails e-commerce e-learning e-signature e.g i.e etc a.m p.m n/a w/c and/or 24/7
sign-in sign-ins sign-on sign-up sign-out log-in log-on log-off opt-in opt-out
follow-up follow-ups set-up check-in check-ins check-out roll-out hand-over hand-off
add-on plug-in co-op co-operation co-ordinate co-ordination well-being ad-hoc
up-to-date in-house on-site off-site on-call part-time full-time mid-year year-end
month-end end-of-year end-of-month day-to-day one-to-one 1-to-1 face-to-face real-time
long-term short-term high-level low-level top-level cross-team re-send re-sent re-run
re-open pre-sales post-sales covid-19 wi-fi
```
<!-- built-in-generic-list:end -->

Changing the list needs a test change and a CHANGELOG entry.

A phrase is specific if at least one of its tokens is specific. Examples:
- `"orders-api migration"` is specific;
- `"2025 contract"`, `"stock report"` and `"follow-up meeting"` are generic.

`subject:` values are classified the same way.

**Verdict** (`guard.rs`). `narrowed(node)` is true when every message the node can match
must also match a narrowing leaf:

| Node | `narrowed` |
|---|---|
| specific phrase or word, `subject:` with a specific value | true |
| `participants:` with a valid address | true |
| generic phrase or word, `from:`/`to:`/`cc:`/`bcc:`, `kind:`, `itemclass:`, `sent`, `date` | false |
| `NOT x` | false |
| `a AND b AND …` | true if any child is narrowed |
| `a NEAR(n=N) b` | as `a AND b` |
| `a OR b OR …` | true only if every child is narrowed |
| parentheses | same as the inner node |

The query passes if `narrowed(root)`. For example:
- `"retention" AND participants:alex@contoso.example` passes;
- `NOT "orders-api"`, `kind:email`, `subject:retention` and
  `(participants:alex@contoso.example OR kind:email) AND "retention"` fail.

Only `participants:` counts towards narrowing, for two reasons. The operating rule this
tool enforces names `participants:`. And how `from:` and `to:` treat Teams messages has not
been observed. To restrict by sender, write `participants:x AND from:x`.

Known errors:
- a name that is a common word (`Slack`) or several (`"Silver Lantern"`) is refused without
  `--agreed-term` or `guard.specific_terms`;
- an ordinary word in another language is not on the English list and passes as a name;
  `kql` and the `search create` plan name each word that passed only by rule 7, and the
  action plans count them and list them as `uncommonWords` (an untrusted key, because the
  saved query is tenant text), so the approver can check each;
- some broad hyphenated words not on the list are accepted.

The remedies are the config lists and the reasoned override. `purview kql` shows each leaf's
class and the rule that decided it.

Since phase 7 (PR 7.1), a term that is generic across the tenant can be specific to named
people (a surname alone), so the generic-term rule depends on where the query runs
(`kql::Override::Named`).

- **A tenant-wide search** (no sources): unchanged.
- **`search create` with at least one `--person` or `--team`:** the generic-term rule is not applied;
  the check still runs before sign-in, and parse errors and web addresses are still
  refused. The plan's uncommon-word warning does not say "every mailbox" for such a
  search.
- **An action on a named search** whose sources the action preflight has verified
  against the plan (section 6.4): the generic-term rule is not applied; parse errors and
  web addresses are still refused. A search with sources that fails that verification is
  refused before the guard runs.

A `participants:` restriction may leave out documents, which have authors, not
participants (Assumption). Until that is observed, the plan warns when a search with
OneDrive or site sources uses an address restriction (`participants:`, `from:`, `to:`,
`cc:` or `bcc:`), on `search create` and on actions alike.

### 6.4 Action preflight on an existing search

`estimate`, `report` and `export create` all run these steps before planning:

1. Resolve `<search>` by id, or by an exact name that must be unique.
2. `GET` the search. Its `dataSourceScopes` must equal `allTenantMailboxes` exactly. If it
   is absent or has any other value, the action is refused with `ScopeUnverified` or
   `ScopeNotAllowed`. These have no override.
3. `GET` the search's `custodianSources`, `noncustodialSources` and `additionalSources`
   (Docs). Each must return an empty `value`, read to its last page. If any has an entry, the
   action is refused with `SearchHasSources`. If any read fails, it is refused with
   `ScopeUnverified`.
4. Run the guard on the current `contentQuery`. A missing query is refused. A query outside
   the supported subset is refused with `KqlNotUnderstood`, whoever created the search. A
   query that is not narrowed is refused unless `--allow-generic --reason` is given.
5. The plan shows the scope, the full KQL and the guard verdict.

When the override is used, the reason goes into the operation's `description` for `report`
and `export create` (Docs: the export actions accept `description`; the trace showed it null
when not sent, Observed (trace)). An estimate has no description field, so the reason is
recorded only in the plan output and in the download manifest.

Whether `GET` on a search returns `dataSourceScopes`, and whether the three source reads
work on v1.0, is observed in PR 1.4 before any action ships. If one of them is not
available, the actions stay refused, with that check named, until a reviewed design replaces
it.

Since phase 7 (PR 7.1), `dataSourceScopes` must still equal `allTenantMailboxes` exactly
(step 2, with `ScopeUnverified` and `ScopeNotAllowed`), but it no longer tells the two
accepted shapes apart, because a search with a mailbox source reads
`allTenantMailboxes` and searches only its sources (`docs/api-notes.md`, PR 7.0).
Anything other than these two shapes is refused:

- **Tenant-wide:** the three source lists empty, as before, and no intended-list markers
  in the description. Markers with empty lists mean a named search whose sources never
  landed, and refuse with `SourcesUnverified`. Additional sources with no list refuse with
  `SearchHasSources`, as before.
- **Named:** `custodianSources` and `noncustodialSources` empty; exactly one well-formed
  intended list in the description; `additionalSources`, read to its last page, equal to
  it: each `userSource` with the listed object id and `mail` and `includedSources`
  exactly `mailbox` (and, when the read-back carries `email`, that address), each
  `siteSource` with the listed URL, none missing, none extra, none with a `holdStatus` other
  than the string `0` or `notApplied` (a missing one included; section 6.5), and at least
  one mailbox (person or team). For a team the id is the group object id and the address
  is the group mailbox (Observed, #89). A source's `@odata.type` must be exactly `userSource` or `siteSource` of
  `microsoft.graph.security`. A search whose `description` is absent from Graph's answer,
  or not a string or `null`, refuses with `SourcesUnverified`, because only the list tells
  a search whose sources never landed from a tenant-wide one. Duplicate or malformed
  markers, a difference or a site-only list refuses with `SourcesUnverified`; a list that
  cannot be read refuses with `ScopeUnverified`, as before. The message names sources by
  kind and position, never by address.

The plan pins the search id, its scope, its query and the canonical source list it
verified, and its effects say the action runs over "only the named sources of its intended
list" instead of every mailbox. After approval, just before the action is sent, `recheck`
reads the search and all three lists again with the same checks: a scope that is no longer
`allTenantMailboxes` refuses as before (`ScopeUnverified` or `ScopeNotAllowed`), sources
that no longer equal the description refuse with `SourcesUnverified`, and a verified list
that differs from the one the plan showed, not only from the description, refuses with
`SearchChanged`.

After an estimate on a named search, the command compares the Locations file with the
intended sources (`action::location_warnings`), because Graph once refused a source as
present that its list did not show (`docs/api-notes.md`, PR 7.0). Which Locations column
identifies a site is not yet observed (one named mailbox with no hits was listed, and a
named mailbox's primary and system rows carried its address, Observed,
`docs/api-notes.md`),
so the comparison is by subtype, as warnings only: the number of distinct `Site` and
`OneDriveSite` locations against the sites and OneDrives listed, and no mailbox location at
all when the list has a mailbox.

### 6.5 No holds

- The search body's `dataSourceScopes` has a type that can only serialise to
  `"allTenantMailboxes"` (section 7.5).
- No write route touches custodians, sources or holds (section 4.3). The reads that close,
  the action preflight and the hold reads need are `GET` routes.
- Every create plan says "Places no hold", and so does the default case description.
- The Graph documentation's sample custodian response shows `holdStatus: applied` (Docs).
  That is why custodians stay out of every phase.

Since phase 7, one write route adds search sources (`AddSource`), so the second bullet
reads "No write route touches custodians, non-custodial sources or holds". Every source
read back so far carried `holdStatus: "0"`, and the case's custodians, non-custodial data
sources and legal holds stayed empty after each add (Observed, PR 7.0). `holdStatus` is
documented as `notApplied`, `applied`, `applying`, `removing` or `partial`, with no numeric
values; `"0"` appears only in the documentation's example answers (Docs), so reading it as
not on hold is Derived. The action preflight refuses a source whose `holdStatus` is anything
else (section 6.4). The portal's Hold policies tab is still to be checked live. The Graph
v1.0 documentation lists and adds additional sources but removes only custodian and
non-custodial ones (Docs), and the tool's one `DELETE` releases a hold policy only, so its
recovery from a wrong source is a new search.

Built in PR 8.2: section 6.10 replaces the second bullet's rule for holds.
Create plans other than `hold create` and `hold source add` keep "Places no hold".

### 6.6 Teams context and the row-count warning

`additionalOptions: teamsAndYammerConversations` collects the conversation around each Teams
hit. `report` and `export create` require exactly one of `--teams-context` and
`--no-teams-context` on every run, dry runs included, checked before sign-in; no flag or both
is an argument error (exit 1, `CommandFailed`): "Choose exactly one of --teams-context to
include messages surrounding Teams hits or --no-teams-context to collect hits without those
surrounding messages." A standing setting cannot say whether a collection is for counting
hits or for reading around them, so `defaults.teams_context` no longer decides; it is
accepted in `config.json` and ignored (changed in #45). There is no exemption for a search
that cannot match Teams items: the commands see the search's query only after sign-in.
A request without context was accepted for `report` (PR 2.5) and for `export create` (in
field use of v0.7.1, where the report held about one row per estimated item, against several
times the estimate with context on; `docs/api-notes.md`); that the messages around each hit
were left out was not checked item by item. The plan always shows the choice.

When the search's query cannot match Teams items (`kql::parser::excludes_teams`: every OR
branch restricted by `kind:email` or `NOT kind:microsoftteams`), the plan says "The search excludes Teams messages, so this
choice is expected to add no Teams context." and leaves out the growth estimates below.

With Teams context on, the `report` plan warns that rows can far exceed the estimate. In
one observed tenant, with Teams context on:
- a small report held about 10 rows per estimated item;
- a large one about 37, or about 3 unique items per estimated item.

With Teams context off (`--no-teams-context`), or a search that excludes Teams, the plan
says instead that the one report observed without it held one row per estimated item
(PR 2.5, Observed), and, when the latest estimate includes an item count, gives that many
rows.

One pair of reports of the same search compared the two choices: the report with Teams
context on held about 14 times the rows and about 12 times the unique items of the report
with `--no-teams-context` (Observed, one pair). The plan does not quote this pair, because
its warning gives rows per estimated item; the plan's rows per estimated item without Teams
context were not worked out for this pair, so its "one report observed" wording stands.
Another report with Teams context on held about 1.1 rows per estimated item (Observed,
`docs/api-notes.md`), so the rows per estimated item depend on the query as well as on the
choice (Derived).

The estimate seems to count a Teams conversation once, while the report lists each message
and each mailbox copy (Derived).

### 6.7 Duplicates and unclear outcomes

**Concurrent operations.** The operations list has no search identifier and shows reports
as `exportResult` (Observed). So the preflight for an action lists the case's operations and
looks for any `notStarted` or `running` operation that might be a duplicate:
- for `estimate`: any active `estimateStatistics`;
- for `report` or `export create`: any active `exportResult`.

The plan names each one with id and creation time, as "may be a duplicate". Approval then
also needs `--allow-concurrent`; `--yes` alone is not enough.

**`--after-running`** (#48) on `estimate`, `report` and `export create`, in conflict with
`--allow-concurrent`: before the plan, the command lists the case's operations until none of
its kind is unfinished (`action::wait_for_active`), at the interval and for at most the
timeout of `--poll-interval` and `--wait-timeout`, which bound the wait for the command's
own operation separately afterwards. It then reads the search again and plans, so the plan
and the approval are of the case after the wait; a `--yes` given up front approves that
plan. The recheck after approval lists the operations once more, and an operation started
in between is refused as before. At the deadline the command exits 5, and on Ctrl-C 130,
with `{"caseId", "waitingFor": [ids], "elapsedSeconds", "resume": [ … ], "error"}` and no
POST (`Planned::Stopped`); `resume` names the account, as for an operation wait. One
deadline covers the whole wait, the search reads between two waits included; a list read
is abandoned at the deadline or on Ctrl-C, and one that ends after the deadline does not
count, whatever it says, a failed one included; the read of the search after a wait is
under the same deadline and Ctrl-C. A dry run does not wait. An unfinished entry that
cannot be read, or whose status the tool does not know, is not waited for, and the plan is
made from that same list, so it is blocked as without the flag. A read that fails while waiting ends the command with that error.
Progress lines follow the rule of an operation wait (a terminal, without `--verbose`). The
flag conflicts with `--no-wait`, whose runs take no timing flags.

PR 1.4 checks whether `GET …/operations/{id}?$expand=search` (Docs: estimate and export
operations have a `search` relationship) returns the search. If it does, the preflight
resolves active operations and warns only about those on the same search.

**Unclear write outcomes.** After a timeout, reset, 5xx or 429 on a POST, the tool does not
retry. It lists what might have been created, as candidates, and exits 1 with
`WriteOutcomeUnknown`:
- `case create`: cases with the same name;
- `search create`: searches with the same name in the case;
- an action: operations created by the signed-in account since the request was sent. For
  `estimate`, those listed as `estimateStatistics`. For `report` and `export create`, the
  list shows both as `exportResult`, so each candidate is resolved by a single GET (at most
  10) and shown with its true action. Any left unresolved are shown as "report or export".
- `case close`: a `GET` on the case, reporting its current status.

Names are not unique, so a match is only a candidate. The user decides whether to run the
command again.

Settled in PR 2.2: reconciliation keeps the entries of pages read before a page failed, and
names each candidate by id with its status (a case) or creation date. Notes follow the
candidates: that none was listed, that the list stopped early, that some entries had no
readable name. A failed check is reported by its error code and HTTP status only, because
the message can hold text Graph quoted back.

### 6.8 Secrets

- Tokens persist only in the operating-system credential store. No command prints a token.
  There is no `auth token` command and no `--print` flag. This rules out the prototype's
  token-printing helper.
- Secrets are held in `SecretString` from the moment they are received.
- **The Redactor.** It holds every secret value the process has seen, until it exits:
  access tokens of both kinds, refresh tokens (including ones already superseded by
  rotation) and the device code. Every sink writes through it: stdout,
  stderr, trace files and the manifest. It replaces those values, and any string matching the
  JSON Web Token pattern `eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*`, with
  `[redacted]`. URLs pass through `redact::url` (section 4.9).
- **Error details are allow-listed.**
  - OAuth errors keep `error`, `error_description` (after redaction), `error_codes`,
    `trace_id`, `correlation_id` and `timestamp`.
  - Graph errors keep `code`, `message` (after redaction), `innerError.request-id` and
    `innerError.date`. A `code` that is not a plain identifier (1 to 64 ASCII letters,
    digits or `_`) is dropped where the error is read, so the error reads as `GraphError`:
    any other text could quote an address.
  - Download errors keep the status and the kept headers.
- **Canary tests** (section 8.5). Distinct marker values for the access tokens, refresh
  tokens and download token are put through success, failure, redirect, refresh rotation
  and timeout paths. After a refresh rotation, a mock reflects the *old* refresh-token and
  access-token canaries back in an error body. Afterwards, stdout, stderr, the trace
  directory, the config directory and the data directory are scanned byte by byte, and none
  of the markers may appear.

### 6.9 Volume

Settled in the volume-warning PR: `estimate` warns loudly when a search finds more than a
person can work with, so that the query is narrowed or the scope confirmed before a report
or an export collects it. The limits are under `volume` in `config.json` (section 5.5), each
read as `limits` is: `null` or missing keeps the default, any other value of the wrong type
is an error before sign-in that names the key and not the value. `estimate` reads the first
five keys, `report` `max_export_size` (from PR 2.4) and `size_factor_teams_context`, and
`export create` those two and `export_items_per_estimated_item`, so a bad value there stops
no other write.

| Key | Default | Compared with | Evidence |
|---|---|---|---|
| `warn_hits` | 5,000 | `indexedItemCount` | A team running subject access requests stopped for a person above 5,000 items (issue #15; Assumption for other tenants) |
| `warn_hits_per_location` | 1,000 | each `Locations-*.csv` row's `Count` | One mailbox with that many hits usually means the query matches a person's own name or address (Assumption) |
| `warn_location_share` | 50 | the largest `Count` (on a named search, the largest sum of one source's `Count`s) as a percentage of all rows' `Count`, a whole number from 1 to 100 | In field use `warn_hits_per_location` fired for a requester's own mailbox searched by their name and for busy shared mailboxes (Observed, #15); one location holding most of a modest total is the same pattern below that count (Assumption) |
| `warn_location_share_min_hits` | 100 | the sum of the rows' `Count` | A floor, so that a search with a handful of hits does not warn (Assumption) |
| `max_export_size` | `10GiB` | `indexedItemsSize`, plus `unindexedItemsSize` for `export create` and `review-set add` with `--include-partially-indexed` | The size threshold of the same team; an export held items on the order of gigabytes for a few thousand items (Observed) |
| `export_items_per_estimated_item` | 10 | the export report's rows, against `indexedItemCount` | Exports with Teams context on held about 4 and 52 times the estimated count (Observed, two runs); 10 lets the first through and stops the second (section 3.5) |
| `size_factor_teams_context` | 4 | multiplies `indexedItemsSize` for `report` and `export create` with Teams context on and a query that can match Teams items, before `max_export_size`; a number from 1 to 100 with at most three decimal places | One export with Teams context on held about four times its estimated item count, another about fifty-two times (Observed, two runs); using that count ratio as a size factor is an Assumption. Exports with cloud attachments on came out 1.2 to 2.5 times their estimated size (Observed by a user, #15); no factor exists for them, and the plan under `--cloud-attachments` says so |

A value above its limit, not equal to it, passes it. Each limit passed is a line on stderr
starting `warning: VOLUME:`, then one line on what to do; the lines give counts, never a
location's name. `warn_location_share` (#117) is checked over the locations with a count, when there are two
or more and their hits total at least `warn_location_share_min_hits`. The largest passes it
when its hits are more than that percentage of the total, compared exactly. When some
location's hits are not known (the conditions that leave `warn_hits_per_location`
`unchecked`), the share is of the hits counted: it is still warned about, the stderr line
says the true share may be smaller, its entry has `allCounted: false`, and the key is also
in `unchecked`. Estimates often succeed with some failed locations (Observed), so a check
that waited for every count would seldom run. A total too large for a count leaves it
`unchecked`. On a search over named sources (#132) the rows are first summed by their
`Location`, compared ignoring case, and the share is compared by source: the primary and
system locations of a named mailbox carry its address (Observed, PR 7.1), and on a search
over every mailbox one `Location` value carried a mailbox's primary, archive and system
rows (Observed, #132 in `docs/api-notes.md`), so on a search over one person
a per-location check warned on nearly every estimate, one of that person's own locations
holding most of the hits (Observed, #132). That every row of a site or of a OneDrive
carries one `Location` value is an Assumption. "Two or more" is then of distinct `Location`
values with a count, the stderr line says `the locations of one source hold … of N sources
with a count` and points to `result.volume` alone, since no row of `parse locations` shows
a source's sum, and a search whose intended list holds one
source skips the check: nothing is warned, and the key is never `unchecked`. A person's
OneDrive is not counted apart from the person when the list holds that person's mailbox,
so one person with `--with-onedrive` is one source; with two or more sources a OneDrive's rows are still summed under their own
`Location`. By source the largest must also pass halfway between an even split and every
hit, compared exactly: 75% of two sources, 66.7% of three, 55% of ten, so more than half
whatever the count, and under the default of 50% that is the bound that applies (Assumption).
Each person in a chat holds a copy of each message in it, so a search over named people
gave each of them about an even share of the hits, and the setting alone warned on it
(Observed, in field use of v0.7.1); the stderr line then names the halfway point too. The
entry's `shareOf` is `source` or
`location`, and by source its `locations` counts the distinct `Location` values. Its entry in `over` has `value`, the share in percent to one decimal place,
rounded up (51 of 101 hits is 50.5), and names the location as `location`, with its
`hits`, the `totalHits`, the number of `locations` counted and `allCounted`: `location` is
wrapped by `--wrap-untrusted`, and the stderr line names `parse locations` instead (by
source, `result.volume` alone). `result.volume` carries the same (section 3.5). A count Graph did not give
or gave as something other than a count (which also gets the warning of section 7.1) leaves
that limit in `unchecked`. `warn_hits_per_location` is `unchecked`, and still in `over` when a
readable row passed it, unless the estimate `succeeded`, the zip was read, `collection` is
`complete` and every Locations row has a count. So a failed location in either file, a row with no location, a
file with no `Count` column and a second Locations file all leave it `unchecked`. An estimate that did not succeed or
partly succeed has every limit `unchecked` (on a search over one source, every limit but
`warn_location_share`, which it does not have) and prints no volume warning: its counts are not
used. The warning never changes the exit code, `--strict` included.

The estimate undercounts what a report or export collects. With Teams context on, exports
held about 4 and 52 times the estimated count (Observed, two runs), and a report about 10 to 37
rows per estimated item (section 6.6). So `estimate` compares the estimate's size unscaled,
since it does not know the export settings, and the export can be several times larger;
`report` and `export create` scale it by `size_factor_teams_context` when Teams context is on
and the query can match Teams items
(section 3.5).

Settled in PR 2.4: `report` refuses a search whose latest estimate passes `max_export_size`
unless `--allow-large --reason` is given (`TooLarge`; `export create` does the same from PR 4.1). The
latest estimate is the search's `lastEstimateStatisticsOperation` (Observed: it answers 200
with the estimate's fields and no `@odata.type`, so the record is read as an estimate by its
`action`).
With no size to compare, it refuses too (`VolumeUnchecked`): Graph's HTTP error on that read
(by code and status only; 404 is read as "no estimate", an Assumption), an answer with no
operation in it (204 or `null`), an answer that is not an
`estimateStatistics` operation with estimate detail, one not finished or that did not
succeed, a partial success within the limit (its size is a lower bound; above the limit it
is `TooLarge`), an estimate created before the search's `lastModifiedDateTime` (it may count
another query), either time missing, no readable id, or no `indexedItemsSize` (or, with
`--include-partially-indexed` on `export create` or `review-set add`, no
`unindexedItemsSize`). Running an
estimate does not change the search's `lastModifiedDateTime` (Observed). `--allow-large
--reason` overrides all of these, and the plan warns `VOLUME:`. A read that gets no answer
from Graph, or a token that cannot be refreshed, is the command's error, which no flag
overrides. `report` reads only `volume.max_export_size` and
`volume.size_factor_teams_context`, so a bad estimate-only key does not stop it.

### 6.10 Holds (phase 8; built in PR 8.2 and PR 8.3, sites, OneDrives and teams ahead of PR 8.0b and 8.0c)

`hold create` and `hold source add`, with or without a query, are built (PR 8.2), and so is
`hold release` (PR 8.3). The rules for sites, OneDrives and teams are built ahead of the
live checks PR 8.0b and 8.0c. Placement in the forms sent is Observed in field use
(`docs/api-notes.md`, "PR 8.0b and 8.0c"), and so is each source reaching `applied` later,
with the policy itself still reading `error`; that policy was released while it still read
`error` ("PR 8.3: releasing a hold"), so whether such a policy leaves that state by itself,
and a query hold on a site, stay Not checked until those checks finish, and
the maintainer decided on 15 December 2026 to release them ahead of that (section 11,
PR 8.2).
This section replaces section 6.5's rule that no write route
touches holds, and section 1's non-goal. The commands, the effective scope,
and the replacement procedure are in section 3.5.

**What a hold does (Docs).** A hold keeps the content of its mailboxes and sites, including
what users delete, "indefinitely for litigation, internal investigations, and other legal
actions", until the hold is released ("ediscoveryHoldPolicy resource type"). It may take up
to 24 hours to take effect, and the hold appears on each mailbox among its holds, with the
prefix `UniH` for an eDiscovery case hold ("Manage hold policies for eDiscovery cases").
Every held user needs a licence with eDiscovery hold rights ("Create holds in
eDiscovery").

**Rules for placing a hold** (`hold create`, `hold source add`).

- The case must be active. The tool does not require that it created the case or the hold
  (section 3.5, "Whose hold").
- Every person and team is named on the command line and looked up in the directory before
  the plan; a `--site` is checked for its form only, and must name a site's root, since a
  hold on a subsite is placed on its parent site (Docs). Nothing is added from a group's
  membership, a search, or a pattern. A refusal names the flag and its position, never the
  value (section 3.5, phase 7).
- No query flags: a hold holds all content in its sources, and the effects below say so.
  With them, it holds what the query matches, and the effects say instead (for `hold
  source add`, which takes no query flags, the choice follows the hold's own
  `contentQuery`, as read and checked against its list's digest: no query, by section 3.5's
  rule (absent, `null`, empty or only white space), gives the all-content wording, any other the query-based wording and its warnings): "Places a
  query-based preservation hold on N sources. Content that matches the query, including
  items users delete, is kept until the hold is released. Content that does not match is
  cleared every seven to fourteen days, except in a location where more than five holds
  apply, where nothing is cleared; partially indexed items are always kept." (Docs, "Create
  holds in eDiscovery".) It warns that a query-based hold needs a higher licence tier (Docs), and, when the query relies on
  keywords (any word, phrase or `subject:`, under a `NOT` included; section 3.5), that
  keyword conditions do not apply reliably to encrypted or partially indexed items, and
  that date, participant and type conditions are the reliable ones (Docs). `itemclass:` is
  refused in a hold's query until #34 is observed. A hold with a site or OneDrive source
  takes only `--term` and `--kql`, since the mail properties the other flags build do not
  select files, and its plan says which restrictions in `--kql` do not apply to files;
  `date>=` and `date<=` in its query are each refused unless a later comparison over
  known documents (not part of PR 8.0b) passes that operator. The guard's generic-query refusal does not apply to a hold. `hold source
  add` refuses a hold that is disabled or whose query is not the one its list records,
  since it would no longer do what its plan said.
- The plan lists every request and every source, and, for a hold without a query (by its
  flags for `hold create`, by its verified `contentQuery` for `hold source add`), its
  effects say: "Places a preservation hold on N sources. Their content, including items users delete, is kept
  until the hold is released, for as long as that takes. The hold is listed in the case's
  Hold policies, on each held mailbox, and in the tenant's hold reporting. It may take up to
  24 hours to take effect." Warnings: each held user needs a licence with eDiscovery hold
  rights (Docs); a team's group mailbox holds its standard-channel posts, not its files,
  which are in the team's SharePoint site and held only when that site is given with
  `--site`, nor its members' chats and OneDrives (Docs); each private or shared channel has
  its own SharePoint site (Docs), which the team's site does not cover (Derived) and which
  is held only when given with `--site`; a hold cannot be narrowed later by this tool.
- One approval covers the create and its source requests (section 6.2's series), with the
  placeholder `{hold}` bound only from the create's own answer.
- Approval needs the case's display name typed at a terminal, for `hold create` and `hold
  source add` alike, or `--yes`. `--dry-run`, `--expect-digest`, `--no-write` and the
  read-only refusal apply as to every write.
- A series that stops part way leaves a hold with some of its sources: it holds those, and
  the result says which are missing. `hold source add` adds them from the hold list. `hold
  release` removes the whole hold, and only under the release rule ("Replacing a hold"
  below): not before a replacement made with `hold create` is verified, unless `hold get`
  shows the hold holding no source.

**Rules for releasing a hold** (`hold release`).

- One hold per run, named by `--hold-id` only, found in the case's complete hold list and
  read by that id.
- Any hold in an active case may be released. `naming.marker` is shown in the plan for
  information only.
- Preflight reads the case, the policy and both source lists to their last pages and
  establishes the effective scope; anything incomplete refuses (`HoldPrecheckFailed`,
  `HoldScopeUnverified`). The plan shows the whole scope, and its digest covers the subject
  of section 3.5 (the hold's id, name, description, query and enabled state, and each
  source's kind, id and scope fields), not `status`, `errors` or `holdStatus`. Its tenant
  text sits under keys of `output::UNTRUSTED_KEYS`, so `--wrap-untrusted` wraps it.
- The hold's current query is compared with the digest its hold list records (section
  3.5, "Query check"); `changed` or `unreadable` warns without refusing, and the check is
  made again after approval.
- When the case holds any other hold, the plan always warns how to release a replaced hold
  safely (section 3.5, "Replacing a hold"), since a hold whose series stopped part way can
  read `Success` and enabled.
- After approval all of them are read again, and a change in the subject refuses with
  `HoldChanged`; a change only in `status`, `errors` or a `holdStatus` does not.
  Graph offers no conditional delete, so a source added after the recheck is released too.
- The plan's effects say: "Deletes the hold policy and releases every mailbox and site in
  it. Other holds and retention policies on those locations are not changed." Its warnings
  say: "Once no hold keeps it, content in these locations may be permanently deleted by
  retention policies, by users emptying deleted items, or by site deletion. Microsoft
  describes a delay hold of up to 30 days after a location leaves a hold, handled
  differently for mailboxes and for sites; other holds and retention policies can keep
  content longer. Placing a new hold later does not bring back what was deleted, and this
  tool cannot undo the release." The first sentence of the effects is Docs ("Manage hold
  policies for eDiscovery cases", under "Delete a hold policy": the action "might result in
  permanent deletion of any content currently being preserved"); the delay hold is Docs for
  removing a location and for closing a case ("Create holds in eDiscovery"), and an
  Assumption for deleting a policy.
- Approval needs the hold's display name typed at a terminal. An effective `--yes`, the flag
  or `PURVIEW_YES=true`, approves only with a matching `--expect-digest`, at a terminal or
  not.
- The one request is `DELETE …/{case}/legalHolds/{hold}` (`WriteRoute::ReleaseHold`), sent
  once by `send_write`, never retried; an unclear outcome reads the policy once and exits 1
  with `WriteOutcomeUnknown`. A 404 afterwards shows only that the policy no longer reads.

**What does not change.**

- `case close` still refuses a case with any hold (`CaseHasHolds`), because closing a case
  turns its holds off (Docs, "Create holds in eDiscovery") without these checks.
- The action preflight (section 6.4) still refuses a search source whose `holdStatus` is
  anything but not applied, and `sources::IntendedList` still requires a mailbox. A hold
  placed by `hold create` is a separate policy with its own list type, and does not change
  a search's sources: a search source's `holdStatus` read `0` while the case's hold had
  that mailbox applied, and an estimate over it succeeded (Observed, PR 8.0a). So holds and
  named searches share one case with no change to the preflight (section 12.5, question
  12).
- No custodian or non-custodial route is added. A hold's query and description are never
  changed (that would be a `PATCH`). No single source is removed from a hold.
- `retryPolicy` is not a route in phase 8. In PR 8.0a a source added through Graph read
  `applied` within ten minutes, under a policy that read `success`, with no retry sent by
  this tool (Observed), so no `hold retry` command is needed (section 12.5, question 4).

**Operator policy stays outside the tool.** When a hold is appropriate (a legal matter, a
regulator's request, an employment dispute) is the operator's decision, written in the
operator's own skill. A records-research skill may forbid holds altogether, and the tool
does not know which kind of case it is in. `SKILL.md` will say that holds are for
preservation a requester has asked for in writing, never for research, and that an agent
releases a hold only after the person who asked for it agrees in writing.

---

## 7. Data model

### 7.1 Wire records and validated inputs

Two layers, so a sparse or changed response does not break a whole list:

- **Wire records** (`model/wire.rs`). Every field is optional or has a default; no field is
  required. Each record is read field by field from a `serde_json::Value` rather than
  derived with serde, so a field of an unexpected type becomes `None` instead of failing the
  record, and an element that is not an object is left out of a list with a warning. Each
  record keeps the original JSON in `raw: serde_json::Value` for full views and `--json`.
  Negative or fractional values where a count is expected become `None`, with a warning that
  names the field.
- **Validated inputs** (`model/valid.rs`). A command turns a wire record into what it needs,
  with a targeted error if something is missing:
  - `CaseRef` (id required);
  - `SearchForAction` (id, `contentQuery` and `dataSourceScopes` required);
  - `PollTarget` (id and status);
  - `DownloadableFile` (`fileName` and a `downloadUrl` that passes section 4.7).

  A file with a missing `downloadUrl` still shows in `operation get`; `download` then leaves
  that file out with a `FileNotDownloadable` reason and exit 4 (section 3.5).

Because records are read by hand, no Cargo feature is added for them.

### 7.2 Helpers

The code reads each field from the JSON object with `graph_time` and `read_count` in
`model/wire.rs`, which follow the rules below; the serde forms are kept as the statement of
those rules.

```rust
pub mod graph_time {
    /// Graph timestamps. `0001-01-01T00:00:00Z`, sent for incomplete operations (Observed), and "" become None.
    pub fn option<'de, D: Deserializer<'de>>(d: D) -> Result<Option<DateTime<Utc>>, D::Error> {
        let raw: Option<String> = Option::deserialize(d)?;
        Ok(match raw.as_deref() {
            None | Some("") => None,
            Some(s) => DateTime::parse_from_rfc3339(s).ok()
                .map(|t| t.with_timezone(&Utc))
                .filter(|t| t.year() > 1),
        })
    }
}

/// Counts: tolerate null, negative and fractional values. `size: 0` on estimate files means unknown (Observed).
pub fn count<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(match Option::<serde_json::Number>::deserialize(d)? {
        Some(n) => n.as_i64().filter(|v| *v > 0).map(|v| v as u64),
        None => None,
    })
}

pub fn null_to_default<'de, D, T>(d: D) -> Result<T, D::Error>
where D: Deserializer<'de>, T: Default + Deserialize<'de> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}
```

`count` maps 0 to `None` everywhere. For item counts that loses the difference between zero
and unknown, so counts use `count_or_zero`, which keeps 0, and file sizes use `count`. An
unparseable timestamp becomes `None` rather than an error.

### 7.3 Resources

```rust
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CaseStatus { Active, Closing, Closed, #[default] Missing, Other(String) } // from String

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaseRecord {
    #[serde(default)] pub id: Option<String>,
    #[serde(default, deserialize_with = "null_to_default")] pub display_name: String,
    #[serde(default)] pub description: Option<String>,
    #[serde(default, deserialize_with = "status::case")] pub status: CaseStatus,
    #[serde(default, deserialize_with = "graph_time::option")] pub created_date_time: Option<DateTime<Utc>>,
    #[serde(default, deserialize_with = "graph_time::option")] pub closed_date_time: Option<DateTime<Utc>>, // Docs
    #[serde(default)] pub created_by: Option<serde_json::Value>, // read through identity::upn(&Value)
    #[serde(skip)] pub raw: serde_json::Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchRecord {
    #[serde(default)] pub id: Option<String>,
    #[serde(default, deserialize_with = "null_to_default")] pub display_name: String,
    #[serde(default)] pub description: Option<String>,
    #[serde(default)] pub content_query: Option<String>,
    #[serde(default)] pub data_source_scopes: Option<String>, // flags enum as comma-separated string (Docs)
    #[serde(default, deserialize_with = "graph_time::option")] pub created_date_time: Option<DateTime<Utc>>,
    #[serde(default)] pub created_by: Option<serde_json::Value>,
    #[serde(skip)] pub raw: serde_json::Value,
}
```

`raw` is filled by a wrapper that deserialises from a `Value`, clones it, and parses the
record from the clone. Identities stay as `Value` so that new fields survive into JSON
output. `identity::upn` and `identity::display_name` read them.

### 7.4 Operations

```rust
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum OperationStatus { NotStarted, Running, Succeeded, PartiallySucceeded, Failed, SubmissionFailed, #[default] Missing, Other(String) }

impl OperationStatus {
    pub fn is_terminal(&self) -> bool { !matches!(self, Self::NotStarted | Self::Running) }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationRecord {
    #[serde(rename = "@odata.type", default)] pub odata_type: Option<String>,
    #[serde(default)] pub id: Option<String>,
    #[serde(default, deserialize_with = "null_to_default")] pub action: String,
    #[serde(default, deserialize_with = "status::operation")] pub status: OperationStatus,
    #[serde(default, deserialize_with = "count_or_zero")] pub percent_progress: Option<u64>,
    #[serde(default, deserialize_with = "graph_time::option")] pub created_date_time: Option<DateTime<Utc>>,
    #[serde(default, deserialize_with = "graph_time::option")] pub completed_date_time: Option<DateTime<Utc>>,
    #[serde(default)] pub created_by: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "result_info::tolerant")] pub result_info: Option<ResultInfo>, // Docs; the prototype read it
    #[serde(skip)] pub raw: serde_json::Value,
}

/// Graph documents `code` and `subcode` as Int32 (Docs). `tolerant` reads the field as a `Value`,
/// keeps it in `raw`, and fills each member only when it has the expected type; a member of any
/// other type becomes None, so an unexpected shape never hides the operation.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ResultInfo { pub code: Option<i32>, pub subcode: Option<i32>, pub message: Option<String>, pub raw: serde_json::Value }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source { List, Single }

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Action { Estimate, ExportReport, ExportResult, ExportReportOrResult, Other(String) }

impl OperationRecord {
    /// The list shows exportReport as "exportResult" (Observed); only the single GET tells them apart.
    pub fn action(&self, source: Source) -> Action {
        match (self.action.as_str(), source) {
            ("estimateStatistics", _) => Action::Estimate,
            ("exportReport", _) => Action::ExportReport,
            ("exportResult", Source::Single) => Action::ExportResult,
            ("exportResult", Source::List) => Action::ExportReportOrResult,
            (other, _) => Action::Other(other.to_owned()),
        }
    }
    /// Dispatch on `@odata.type` (Observed on single GETs); None when absent, as in list entries.
    pub fn detail(&self) -> Option<OperationDetail>;
}

pub enum OperationDetail {
    Estimate(EstimateDetail), SearchExport(ExportDetail),
    AddToReviewSet(AddDetail), ReviewSetExport(ReviewSetExportDetail),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EstimateDetail {               // "#microsoft.graph.security.ediscoveryEstimateOperation" (Observed)
    #[serde(default, deserialize_with = "count_or_zero")] pub indexed_item_count: Option<u64>,
    #[serde(default, deserialize_with = "count_or_zero")] pub indexed_items_size: Option<u64>,
    #[serde(default, deserialize_with = "count_or_zero")] pub unindexed_item_count: Option<u64>,
    #[serde(default, deserialize_with = "count_or_zero")] pub unindexed_items_size: Option<u64>,
    #[serde(default, deserialize_with = "count_or_zero")] pub mailbox_count: Option<u64>, // Graph's count; not the locations with hits
    #[serde(default, deserialize_with = "count_or_zero")] pub site_count: Option<u64>,
    #[serde(default)] pub report_file_metadata: Vec<FileRecord>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportDetail {                 // "#microsoft.graph.security.ediscoverySearchExportOperation" (Observed)
    #[serde(default)] pub display_name: Option<String>,
    #[serde(default)] pub description: Option<String>,
    #[serde(default)] pub export_criteria: Option<String>,
    #[serde(default)] pub export_location: Option<String>,
    #[serde(default)] pub additional_options: Option<String>,
    #[serde(default)] pub export_format: Option<String>, // shown, never used to decide the action
    #[serde(default)] pub export_file_metadata: Vec<FileRecord>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRecord {
    #[serde(default)] pub file_name: Option<String>,
    #[serde(default, deserialize_with = "count")] pub size: Option<u64>,
    #[serde(default)] pub download_url: Option<String>, // validated into DownloadableFile at download time
}
```

The trace showed `exportFormat: "pst"` on `exportReport` operations (Observed (trace)). The
action therefore comes only from `action` on the single GET, which the notes support.

### 7.5 Request bodies

For a team the existing mailbox body sends a `userSource` with the group’s mail address
and `includedSources: "mailbox"`. Graph accepted this body and returned the group object
id, mailbox inclusion and `holdStatus: "0"` (Observed, #89).

```rust
/// Serialises only as "allTenantMailboxes".
#[derive(Debug, Clone, Copy, Default)]
pub struct AllTenantMailboxes;
impl Serialize for AllTenantMailboxes {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { s.serialize_str("allTenantMailboxes") }
}

#[derive(Serialize)] #[serde(rename_all = "camelCase")]
pub struct CreateCase<'a> { pub display_name: &'a str, pub description: &'a str }

#[derive(Serialize)] #[serde(rename_all = "camelCase")]
pub struct CreateSearch<'a> {
    pub display_name: &'a str, pub description: &'a str, pub content_query: &'a str,
    pub data_source_scopes: AllTenantMailboxes,
}

#[derive(Serialize)] #[serde(rename_all = "camelCase")]
pub struct EstimateRequest { pub statistics_options: &'static str } // "includeQueryStats"

#[derive(Serialize)] #[serde(rename_all = "camelCase")]
pub struct ExportReportRequest<'a> {
    pub display_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")] pub description: Option<&'a str>,
    pub export_criteria: &'static str,  // "searchHits"
    pub export_location: &'static str,  // "responsiveLocations"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additional_options: Option<&'static str>, // Some("teamsAndYammerConversations") under --teams-context
}

#[derive(Serialize)] #[serde(rename_all = "camelCase")]
pub struct ExportResultRequest<'a> {
    pub display_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")] pub description: Option<&'a str>,
    #[serde(flatten)] pub options: ExportOptions, // exportCriteria and additionalOptions
    pub export_location: &'static str,
    pub export_format: ExportFormat,      // serialises only as "msg" (the default) or "pst"
}

/// Built in PR 9.8. Serialises as two keys: exportCriteria "searchHits", or
/// "searchHits,partiallyIndexed" under --include-partially-indexed; and additionalOptions
/// "teamsAndYammerConversations,includeReport" or "includeReport", with ",advancedIndexing"
/// appended under --advanced-indexing, which only PartiallyIndexed::WithAdvancedIndexing
/// sends, then the values of `extras` (PR 9.15), one bool per flag.
pub struct ExportOptions {
    pub teams_context: bool,
    pub partially_indexed: PartiallyIndexed,
    pub extras: ExportExtras,
}
pub enum PartiallyIndexed { #[default] Excluded, Included, WithAdvancedIndexing }

/// Built in PR 9.1. Serialises only as "msg" or "pst"; "eml" is deprecated (Docs) and never
/// sent.
#[derive(Debug, Clone, Copy, Default)]
pub enum ExportFormat { #[default] Msg, Pst }
```

Since phase 7, `CreateSearch` keeps `AllTenantMailboxes`, since a search with sources is
created tenant-wide and narrowed by its sources. The body type `AdditionalSource`
serialises as exactly one of
`{"@odata.type": "microsoft.graph.security.userSource", "email": …, "includedSources":
"mailbox"}` or `{"@odata.type": "microsoft.graph.security.siteSource", "site": {"webUrl":
…}}`; no other source type exists in the crate.

Built in PR 8.2 (`Site` with the rest of PR 8.2, ahead of PR 8.0b; the form of `site`
is the constant `HOLD_SITE_FORM`, the example's object, so that PR 8.0b can switch it to
the parameter table's String in one place if Graph refuses the object):

```rust
/// Phase 8. Without a query the hold holds all content in its sources, and contentQuery is
/// left out of the body; with one, it holds what the query matches.
#[derive(Serialize)] #[serde(rename_all = "camelCase")]
pub struct CreateHold<'a> {
    pub display_name: &'a str,
    pub description: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_query: Option<&'a str>,
}

/// Phase 8. One hold source, as the "Create userSource" and "Create siteSource" examples
/// send it (Docs): {"email": …, "includedSources": "mailbox"} or {"site": {"webUrl": …}},
/// with no @odata.type. Whether Graph also accepts @odata.type here is Not checked.
pub enum HoldSource<'a> { Mailbox { email: &'a str }, Site { web_url: &'a str } }
```

`HoldSource` is a separate type
from `AdditionalSource`, so a search body cannot be sent to a hold route or the reverse.

### 7.6 Report and export types

```rust
pub struct LocationRow { pub location: String, pub location_id: Option<String>, pub location_type: String,
                         pub sub_type: String, pub count: Option<u64>, pub size: Option<u64>, pub status: String,
                         pub error_warning: Option<String> }
pub struct FailedLocation { pub location: String, pub sub_type: String, pub message: String }
pub enum Collection { Complete, Incomplete { failed: usize }, Unchecked }
pub struct SummaryFile { pub groups: Vec<Vec<Vec<String>>>, pub values: BTreeMap<String, String> }
pub struct SlimItem { pub class: Option<String>, pub date: Option<DateTime<Utc>>, pub sender: Option<String>,
                      pub title: Option<String>, pub conversation_type: Option<String>, pub recipient_count: Option<u32>,
                      pub workload: Option<String>, pub has_attachment: Option<bool>,
                      pub internet_message_id: Option<String>, pub immutable_id: Option<String> }
// Settled in PR 4.2: `Target path` and `Status` are on the row read (`ItemRow`), not the
// unique item, and the join keeps the row itself.
// Settled in PR 7.2: a document's columns are on the row read too (`ItemRow::document`,
// `DocumentFields`), not the unique item, so `parse items` is unchanged.
pub struct UniqueAgg { pub first: SlimItem, pub kind: KeyKind, pub copies: u64, locations: Vec<u32>, distinct: usize }
pub enum KeyKind { InternetMessageId, ImmutableId, Hash }
pub fn normalise_target_path(p: &str) -> Option<(String /* part */, String /* entry */)>;
```

### 7.7 Message types (phase 5)

```rust
pub struct MsgItem {
    pub class: Option<String>, pub subject: Option<String>, pub internet_message_id: Option<String>,
    pub from: Option<Mailbox>, pub to: Vec<Mailbox>, pub cc: Vec<Mailbox>, pub bcc: Vec<Mailbox>,
    pub sent: Option<DateTime<Utc>>, pub received: Option<DateTime<Utc>>,
    pub headers: Option<String>, pub body: Option<Body>, pub attachments: Vec<AttachmentInfo>,
}
pub struct Mailbox { pub name: Option<String>, pub address: Option<String> }
pub enum Body { Html(String), Text(String), Rtf(String), RtfOnly }
pub struct AttachmentInfo { pub name: Option<String>, pub size: Option<u64> }
pub fn parse_msg(bytes: &[u8]) -> Result<MsgItem, MsgError>; // pure, no I/O
```

---

## 8. Testing and fixtures

### 8.1 Rules and the fixture lint

- Only synthetic data:
  - `contoso.example` and `fabrikam.example` addresses;
  - GUIDs of the form `00000000-0000-4000-8000-0000000000NN`;
  - operation ids such as `aaaaaaaa…0001`.
- No real credential store (tests use an in-memory `CredentialStore`) and no live Graph.
- Real traces are never copied into fixtures. Fixtures are written by hand from the
  documented shapes, or from the key names and types of a trace, with synthetic values.
- **Public-data lint.** `tests/fixture_lint.rs` scans every tracked file under `tests/`,
  `docs/`, `contrib/`, `README.md`, `SKILL.md`, `AGENTS.md` and `CHANGELOG.md`. It fails on:
  - a GUID that is not synthetic and not one of the allowed Microsoft constants (Graph app
    id, eDiscovery app id, the published scope ids, the zero role id);
  - an email address outside `*.example`;
  - a URL whose host and path, compared separately, do not match an allowed pair:

    | Host | Allowed paths |
    |---|---|
    | `graph.microsoft.com` | `/v1.0/…`; an empty path or `/`; permission-scope paths (`/<Name>.<Name>…`, `/.default`) |
    | `login.microsoftonline.com` | any |
    | `*.proxyservice.ediscovery.svc.cloud.microsoft` | `/ediscovery/api/proxy/…` |
    | `learn.microsoft.com` | any |
    | `aka.ms` | any |
    | `github.com` | `/aberoham/…` only |
    | `img.shields.io` | `/github/…` only, with the exact owner/repository pair `aberoham/ms-purview-cli` or `aberoham/ms-entra-cli` as consecutive path segments |
    | `*.example`, `localhost`, `127.0.0.1` | any |

  - **the presence of `docs/reviews/`**, or of any file that names the maintainer's private
    notes or prototype by path. Review history is private and lives outside the published
    tree.
- The lint runs in its own workflow, `public-data.yml`, on every pull request and push to
  `main`, including docs-only changes. `ci.yml` keeps ignoring Markdown, but this workflow
  does not.

### 8.2 Harness

- **`Env`** (`#[doc(hidden)] pub`) carries:
  - the Graph origin and base URL;
  - the token endpoint;
  - the download host pattern and port rule;
  - the credential store, clock, stdin, stdout and stderr, and whether each is a terminal.

  `cli::execute_with(Env, args) -> Outcome` runs the whole command in-process. The release
  binary builds `Env::production()` and reads no environment variable that could change an
  endpoint, so the binary has no test path that could send a token to another host.
- **Origins.** Graph, the token endpoint, the download origin and "foreign" origins each run
  as a separate `wiremock::MockServer` on its own port. `Env` carries a resolver map, passed
  to `reqwest::ClientBuilder::resolve`, so test hostnames reach those listeners. The test
  `Env` also allows `http` for the download scheme.
  - **Sibling-host case.** Two distinct hostnames that both match the production host
    pattern, `alpha.proxyservice.ediscovery.svc.cloud.microsoft` and
    `beta.proxyservice.ediscovery.svc.cloud.microsoft`, map to two listeners. The operation
    names `alpha`; a redirect points to `beta`. The test asserts zero requests at the `beta`
    listener.
  - **Changed-port case.** The same hostname on a second listener's port; the test asserts
    zero requests there.
- **Replay.** `support/replay.rs` answers from an `exchanges/*.json` sequence, one script
  shared by the mock Graph and the mock download origin. Requests must come in the
  script's order with the script's bodies: another request, a body that differs, and an
  exchange never requested each fail the test. Successive polls are successive exchanges
  (`repeat`). `tests/replays.rs` runs whole commands this way.
- **Comparison with traces.** `tests/scripts/trace-shape.py <trace-dir>…` compares each
  flow with real traces on the maintainer's computer: the keys and JSON types of each
  request and answer, by route, status and kind of record. It prints types and the key names
  that a public fixture has, never a value, and lists an exchange that no trace covers as
  `untraced`. CI runs only its tests, since traces are never published.
- **Generators.**
  - `support/zipgen.rs` builds zips from CSV text.
  - `support/msggen.rs` builds `.msg` files with `cfb`'s writer.
  - `support/items_header.rs` builds a 162-column `Items` header from the observed column
    names plus synthetic `Unobserved column NN` names, so the parser cannot depend on the
    column count or positions.

  The repository holds no binary zips and no binary `.msg` files.

### 8.3 Fixture files

```text
tests/fixtures/graph/
  cases-list.json                 active, closing and closed cases; a duplicate name across statuses; one entry with null displayName; one without id
  cases-list-page1.json, -page2.json
  cases-list-foreign-nextlink.json
  case-get.json                   with the marker in the description
  case-create-201.json
  searches-list.json
  search-get-mailboxes.json       dataSourceScopes "allTenantMailboxes"
  search-get-no-scope.json        dataSourceScopes absent
  search-get-sites.json           "allTenantMailboxes,allTenantSites"
  search-get-portal-generic.json  contentQuery "retention"
  search-sources-empty.json, search-sources-one.json
  search-create-201.json
  operations-list.json            base fields only; exportReport shown as "exportResult"; placeholder completedDateTime
  operation-estimate-running.json, -succeeded.json   (size 0, ?downloadType=Report)
  operation-exportreport-succeeded.json, operation-exportresult-running.json
  operation-exportresult-succeeded.json              two files
  operation-partially-succeeded.json, -failed.json, -submission-failed.json   (shapes: Assumption, with numeric resultInfo code and subcode)
  operation-failed-resultinfo-strings.json   (resultInfo code as a string: the operation still parses, code becomes None, raw kept)
  operation-unknown-status.json
  operation-missing-id.json, operation-file-missing-url.json, operation-negative-count.json
  action-202-keyform.json, action-202-pathform.json, action-202-wrong-case.json, action-202-foreign-host.json
  case-holds-empty.json (custodians, noncustodialDataSources, legalHolds), case-holds-one.json, case-holds-paged.json
  error-403.json, error-404.json, error-429.json, error-503-retry-after-date.json, error-401.json
tests/fixtures/auth/
  device-code.json, token-graph.json, token-download.json (rotated refresh token), token-poll-window.json (expires_in 360: valid past the 5-minute pre-POST threshold, so the POST goes out without a refresh, then expires during polling)
  id-claims-preferred.json, id-claims-upn-only.json, id-claims-none.json   (JWTs built at runtime)
  aadsts65001.json, aadsts65002.json, authorization-pending.json
tests/fixtures/zips/estimate/      Locations.csv (BOM, primary/archive/system, two Failed), Statistics.csv, Summary.csv, Settings.csv
tests/fixtures/zips/report-small/  Items_0.csv rows (header generated), Locations.csv with one Failed, Summary.csv with all tables, Settings.csv
tests/fixtures/zips/report-multi/  Items_0, Items_1, Items_2, Items_10 rows
tests/fixtures/zips/no-bom/        Locations.csv
tests/fixtures/zips/hostile/       manifest for generated zips: "../evil.csv", 1,001 entries, 2,000:1 entry, lying header size, 70 MiB record
tests/fixtures/export/             report Items_0.csv with Target path rows (one missing part, one duplicate, one unjoined), entries list for the items zip
tests/fixtures/msg/                generator specs: HTML-only with VML text, text-only, UTF-16 HTML, cp1252 binary HTML, quoted history,
                                   Teams message, Teams system message, RTF-only, broken sector chain, recipients and attachments, headers
tests/fixtures/exchanges/          estimate, report, export, case-close, hold-get-sync-timeout, operation-get-review-set-export,
                                   download-review-set-export-report, hold-release-dry-run,
                                   review-set-export
```

### 8.4 Unit tests

- **KQL** (one table for builder and raw forms):
  - every grammar production, and every refused construct (juxtaposition, lowercase
    operators, `ONEAR`, every refused form of `NEAR`, `-x`, `property:(…)`, `body:`, wildcard inside a word, `*` in an
    address, unbalanced quotes and parentheses);
  - every classification rule, including `RETENTION` (generic), `PagerDuty` (specific),
    `"2025 contract"` (generic), `"follow-up meeting"` (generic) and `"orders-api migration"`
    (specific);
  - config precedence;
  - every verdict row of section 6.3;
  - `--allow-generic` without `--reason`, or with a blank reason, refused;
  - `--allow-generic` with a parse error refused.
- **Origins and redaction:**
  - exact-origin equality: scheme, host, port, user information, trailing dot;
  - the download host pattern;
  - `redact::url` keeps only the allowed query keys;
  - the Redactor replaces live secrets and JSON Web Tokens.
- **`Location`:** key form and path form, mixed case, a wrong case id, a foreign host and a
  malformed operation id each give the expected result or error.
- **Routes:** `WriteRoute::all()` equals the fourteen pairs (thirteen POSTs and the release); the
  source scan finds no `PATCH`/`PUT`, and `DELETE` only where section 4.3 allows it.
- **Model:**
  - placeholder date and seven-digit fractions;
  - size 0, negative and fractional counts;
  - null `displayName`; missing `id` in a list does not fail the list;
  - action resolution for list and single GET;
  - `exportFormat: "pst"` on a report does not change its action;
  - `detail()` with and without `@odata.type`;
  - `resultInfo`;
  - `raw` keeps unknown fields, including inside identities.
- **Polling** (fake clock):
  - each status;
  - the deadline enforced during a long `Retry-After` and during a request that hangs;
  - 404 grace only for fresh submissions;
  - Ctrl-C;
  - the interval schedule.
- **Tokens:**
  - lazy refresh at 60 s, and at 5 minutes before a POST;
  - one refresh shared by concurrent callers;
  - a 401 on GET triggers one refresh and one retry;
  - the download token is fetched only after polling;
  - a missing `download` entry triggers one silent refresh;
  - `Debug` of every secret-holding type shows `[redacted]`.
- **File names:** Unicode cut on a character boundary, `.zip` kept, Windows characters and
  reserved names, collisions, `..`.
- **Zip:** each hostile case is refused by the actual-byte counters, and the export entry
  limit is separate from the report limit.
- **CSV:** BOM present and absent; two-field rows; a record over budget; numeric `Items_N`
  order; named missing columns; Summary groups and dates.
- **Items:** dedup key preference; hash fallback counted; copies and distinct locations
  across files; `--max-unique`.
- **Profile:** classes, thread-id senders, domain aliases, local-part merging only within
  internal domains, Teams titles, UTC buckets, filters.
- **Estimate parsing:** the union of failure sources; `Collection` values.
- **Export join:** `normalise_target_path`; duplicate, missing-part and unjoined counts.
- **Naming:** each variable; `{requester}` falls back to `{user}`; unknown variables
  refused.
- **Safety:** plan contents; the digest matches the bytes sent; `--dry-run` wins over
  `--yes`; a read-only session refuses writes; `--allow-concurrent` is needed when a possible
  duplicate exists.

### 8.5 In-process flows (`tests/flows.rs`)

Each flow runs through `cli::execute_with` against separate mock origins.

1. **`case create`:** a name used by a closed case is refused; success with `--yes`; exit 3
   without it; the body is checked byte for byte.
2. **`search create`:** a guard refusal sends no request; success; no request reaches any
   custodian, source or hold path with a method other than `GET`.
3. **Actions on existing searches:**
   - a search without a scope and one with a sites scope are refused;
   - a portal search with a generic query is refused, then accepted with a reason;
   - a search with sources is refused.
4. **`estimate`:**
   - POST, then polls, then download;
   - the download carries the download token and `X-AllowWithAADToken`;
   - the Graph token never reaches the download origin, and the download token never reaches
     Graph;
   - failed locations give `collection: incomplete`, and `--strict` gives exit 4;
   - `--no-download` gives `unchecked`; `--strict` with `--no-download` or `--no-wait` is
     refused by Clap;
   - the same three collection paths are tested for `report` and `export create`, including
     a report zip without `Locations-*.csv`, which gives `unchecked`, or exit 4 under
     `--strict`.
5. **Token expiry mid-poll.** The flow starts with `token-poll-window.json`, so the POST goes
   out with no refresh. The fake clock then moves past expiry during polling, and the test
   asserts:
   - one token-endpoint refresh before the next poll;
   - zero requests at the download listener until `succeeded` (the operation-metadata GETs
     go to Graph and are not counted);
   - the download-token request comes after the last poll.
6. **Download:**
   - 401;
   - a same-origin redirect is followed;
   - a redirect to a sibling host, a changed port or `http` is refused, and the foreign mock
     records zero requests;
   - a truncated body leaves no final file and no temporary file;
   - a size overrun is aborted;
   - an existing target without `--overwrite` is refused before any request;
   - a symlink target is refused;
   - a file created under the final name by another writer while the download runs is kept,
     and the command gives `TargetAppeared`;
   - a manifest write failure after publication gives `ManifestWriteFailed`, and the next
     run downloads the file again, compares it and records the entry;
   - `operation get --check` followed by `download` fetches the evidence file once.
7. **POST timeout:** exactly one POST is recorded; the candidate list is printed; exit 1
   with `WriteOutcomeUnknown`. The same holds for 503 with `Retry-After` and for 429.
8. **`case close`:**
   - refused when holds exist;
   - refused when a hold list has a second page that fails;
   - refused without the marker;
   - typed confirmation through injected stdin;
   - a POST timeout reconciles through `GET` on the case;
   - a `--wait` deadline gives the case-close timeout shape.
9. **`operation list`:** `--action report` without `--resolve` is refused.
10. **Canary sweep.** Flows 4 to 7 run with canary tokens and `--trace` and `--verbose` on.
    Then stdout, stderr and every file under the trace, config and data directories are
    scanned.
11. **Exit-code shapes.**
    - For document-producing commands, exit 0 (including writes and dry runs), 3, 4, 5 and
      130 each give exactly one parseable JSON document on stdout, in the shape section 3.3
      gives.
    - For JSONL commands with a partial failure, stdout holds one valid record per line and
      no trailing error document, and the reasons are on stderr.
12. **Parse pool window** (phase 5). The first item is made slow and the next 1,000 fast.
    The test asserts that no more than `2 × jobs` items are ever admitted and not yet
    written.
13. **`export index` without a report** exits 0 with `joined: null` on every record.

### 8.6 Process tests (`tests/cli.rs`, `assert_cmd`)

Offline contracts only, as in `entra`:
- `version`;
- argument errors as JSON;
- `--no-write` refuses before sign-in;
- `kql` verdicts and exit codes;
- `parse` on generated zips with an empty config directory;
- `export read` refuses a terminal stdout (the test sets a terminal flag through
  `execute_with`, so this one lives in `flows.rs`).

### 8.7 Body reader tests (phase 5)

- Each `msggen` case gives the expected record.
- VML style text never appears in `body`.
- A cp1252 HTML body decodes correctly.
- `--cut-quoted` and `--thread-dedup` give the same results for `--jobs 1` and `--jobs 8`.
- A broken container gives `cfbInvalid`, and the run continues with exit 4.
- **Memory test** (ignored by default): 20,000 generated items of about 300 KB, spread over
  three items zips, read with peak resident memory under 300 MB.
- **CI cross-check:** `tests/scripts/msg-crosscheck.py` runs on the generated zip. Subject, sender,
  sent date and normalised body text must match the Rust reader, apart from the documented
  `unsupportedClass` cases. To and CC are compared too, as sets of local parts. The
  generated items are those of `tests/generated.rs` (section 3.5, "Settled in PR 5.3").

---

## 9. Documentation set

- **`README.md`:** what the tool finds, with commands; a sample `parse locations` table on
  `contoso.example`; Platforms; Why it exists; Install (Homebrew `aberoham/tap/purview`,
  Windows checksum steps, from source); Set up; Safety; Documentation; Licence.
- **`docs/auth.md`:**
  - permissions table and the Purview role;
  - app registration, by hand and with the script, including the script's dry-run and
    `--apply` contract;
  - consent choices;
  - sign-in flows;
  - token storage;
  - the two-resource refresh, and why `auth refresh` never changes scopes;
  - `AADSTS65001` and `AADSTS65002`;
  - environment variables;
  - Microsoft references.
- **`docs/api-notes.md`:**
  - the observed behaviour, each entry labelled and dated;
  - ratios, timings and orders of magnitude, never one tenant's counts;
  - the "not yet observed" list from section 12.

  Every PR that depends on a new observation updates it.
- **`docs/purview.1`:** the manual page, in mdoc: every command and flag, the query flags,
  write safety, the guard, environment, files and exit status. `tests/man_page.rs` fails
  when it names a flag the binary lacks or omits one it has. The Unix release archives
  install it as `share/man/man1/purview.1`. Output columns and JSON shapes stay in
  section 3.
- **`docs/safety.md`:** section 6 in full, including the KQL grammar, the classifier rules,
  the built-in generic list and the known errors.
- **`docs/troubleshooting.md`:**
  - 401 on download;
  - 403 without the role;
  - `ScopeUnverified`;
  - `WriteOutcomeUnknown`;
  - `closing` status;
  - credential-store prompts after an upgrade;
  - device code blocked by Conditional Access;
  - a run that succeeded with failed locations;
  - `CrossOriginRedirect`.
- **`docs/macos-signing.md`:** copied from `entra`, with identifier `com.aberoham.purview`.
- **`SKILL.md`** (`name: purview-cli`, generic). It tells the agent to:
  - ask the requester before creating a case;
  - search the whole tenant only for exact system or vendor names, and use generic words
    only with `--participant`;
  - never place holds;
  - use the naming templates, and close the case when the question is answered;
  - keep Teams context on, and narrow with terms and participants;
  - check `collection` before trusting a count;
  - deduplicate before counting;
  - run `--dry-run`, show the plan, then `--yes`;
  - send `export read` output to a file in the data directory, and hand over summaries and
    references rather than message text.
- **`AGENTS.md`:** structured as `entra`'s:
  - data rules for a public repository, and the public-data lint; review history and
    private notes stay outside the published tree;
  - the architecture map;
  - output contracts and exit codes;
  - transport guarantees, including origins and the no-POST-retry rule;
  - the write allow list and how to change it;
  - credential compatibility;
  - verification commands;
  - "a passing suite does not show the tenant behaves this way; report live checks
    separately and update `docs/api-notes.md`".
- **`CHANGELOG.md`:** as in `entra`.

---

## 10. Release, CI and dependencies

All workflows pin actions by SHA, set `permissions: contents: read` (raised per job only
where needed) and use `persist-credentials: false`. Each sets a `concurrency` group with a
workflow-specific prefix, as `entra`'s do. A newer push cancels an older CI run; release
runs are never cancelled.

**`ci.yml`.** It runs on pushes to `main` and on pull requests, ignoring `**.md` and
`docs/**`.
- **`quality`:**
  - `cargo fmt --check`, `cargo check --all-targets --locked`,
    `cargo clippy --all-targets --locked -- -D warnings`;
  - `actionlint` and `zizmor`;
  - from PR 1.2: `shellcheck contrib/*.sh` and the fake-`az` provisioning tests;
  - from PR 1.7: the signing-script test.
- **`test`:** a matrix of Ubuntu, macOS (the Intel build) and Windows, running
  `cargo test --all-targets --locked` and `cargo build --release --locked`, then (from
  v0.5.0) the release smoke test, `.github/scripts/smoke-fixtures.sh`, on that build and
  the generated fixtures, so that a pull request finds what a tagged release would. The
  release build uses `lto = "thin"` and 16 codegen units, except on a release tag, which
  uses the release profile as shipped.
- **`pst-crosscheck`** (from PR 9.7): as `msg-crosscheck`, on the generated `.pst` files with
  `tests/scripts/pst-crosscheck.py --strict` (section 4.12, question 7).
- **`msg-crosscheck`** (from PR 5.3): Ubuntu, `astral-sh/setup-uv` pinned by SHA and `uv`
  by version; generates the items zip (`cargo test --test generated -- --ignored`), runs
  a debug build's `purview export read` on it, which must exit 4, and runs
  `tests/scripts/msg-crosscheck.py` on both with `--strict` and the expected errors,
  which must exit 0.

**`apple-silicon.yml`.** The `test` job's steps on arm64 macOS, on the same events and on
`v*` tags, without a build cache. Its release build is the shipped profile on `main` and
tags, and the faster one of `ci.yml` on pull requests. It is
separate from `ci.yml`, and the release does not call it, because GitHub at times assigns no
arm64 macOS runner and cancels the job (Observed).

**macOS runners.** The macOS jobs of all three workflows run on the maintainer's own runner,
an arm64 Mac that gives each job a clean virtual machine, when the repository variable
`MAC_RUNNER` holds its label. It runs the Intel build through Rosetta. Without the variable,
and for pull requests from forks or opened by anyone but the maintainer, and runs started by
anyone else, they run on GitHub's `macos-15-intel` and `macos-latest`.

**`public-data.yml`** (from PR 0.1). It runs on every pull request and every push to `main`,
with no path filter, so docs-only changes are checked. It runs the public-data lint only
(section 8.1).

**`release.yml`** (tag `v*`, from PR 1.7):
1. Verify the tag against the `Cargo.toml` version.
2. Call CI and the public-data lint.
3. Build `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-musl`,
   `aarch64-unknown-linux-musl` and `x86_64-pc-windows-msvc`. Check that the Linux binaries
   are statically linked.
4. Package `bin/purview` and `share/doc/purview/`: `README.md`, `SKILL.md`, `LICENSE`,
   `NOTICE`, `CHANGELOG.md`, `docs/` (without anything private; the lint has already refused
   `docs/reviews/`), and `contrib/create-purview-app.sh` (plus `contrib/resign.sh` in the
   Unix archives).
5. Smoke-test each archive with the commands that release ships (section 11 lists them per
   release), and run them again on both signed macOS binaries after notarisation, in the
   signing job. On GitHub's Intel image the Apple silicon binary runs only in
   `verify-apple-silicon`, which the release does not wait for. A
   `fixtures` job runs `tests/generated.rs` once and shares its zips (an estimate zip, an
   export's items zip and its report) as an artifact; `.github/scripts/smoke-fixtures.sh`
   runs the local commands of the v0.2.0 to v0.5.0 smoke tests on them and checks each exit
   code: `parse summary`, `--no-write case create` (`WriteRefused`), `parse items`, `parse
   profile`, `export index` (every entry joined) and `export read` written to a file (exit
   4, two items with an error). The release job downloads only the `purview-*` archives.
6. Sign the macOS builds, as `entra` does:
   - Developer ID, stable identifier `com.aberoham.purview`, hardened runtime and a secure
     timestamp;
   - a temporary keychain under `RUNNER_TEMP`, always removed;
   - signing fails closed if credentials are missing or the signature does not match the
     configured team and identity;
   - notarisation with the team API key, which fails unless Apple returns `Accepted`.
7. Generate checksums, attest build provenance and publish the release.

**Release protection.** This is server-side setup, applied before the workflow is enabled.
`docs/macos-signing.md` records it as `entra`'s does:
- a `release` environment holds the signing and notarisation secrets, restricted to
  release tags, requiring the maintainer's approval, with administrator bypass disabled;
- a ruleset restricts creating, updating or deleting `v*` tags to administrators.

The `aberoham/homebrew-tap` formula `purview` reads releases, as it does for `entra`.

**Cargo dependencies.** Added in the PR that first uses each one:

| Crate | Features | From |
|---|---|---|
| `clap` | `derive`, `env` | 0.1 |
| `serde` | `derive` | 0.1 |
| `serde_json` | (default features) | 0.1 |
| `thiserror` | | 0.1 |
| `tokio` | `rt-multi-thread`, `macros`, `time`, `net`, `io-util`, `fs`, `signal`; `sync` added in 1.1 with the token provider's mutex | 0.1 |
| `dirs` | | 0.1 |
| `keyring` | `apple-native`, `linux-native`, `windows-native` | 1.1 |
| `security-framework` (macOS) | | 1.1 |
| `reqwest` | `json`, `rustls-tls`, `gzip`; no default features. `stream` is added in 1.5 with the download client, which turns gzip off | 1.1 |
| `url`, `uuid`, `chrono` | (default features); add `serde` only where a later PR serialises one of these types | 1.1 |
| `base64` | | 1.1 |
| `async-trait` | | 1.1 |
| `sha2` | | 1.1 (account lock file names) |
| `getrandom` | | 1.2 (PKCE) |
| (no browser crate) | `auth login --browser` runs the platform's opener (`open`, `rundll32 url.dll,FileProtocolHandler`, `xdg-open`) with null standard streams, so a browser cannot write into the command's output | 1.2 |
| `zip` | no default features; `deflate-flate2-zlib-rs` only, which reads and writes deflate without the compression-only `zopfli` that `deflate` adds (plus `deflate64` only if PR 4.1 finds it) | 1.5 |
| `regex` | | 1.6 |
| `csv` | | 2.3 |
| `cfb` | | 5.1 |
| `crossbeam-channel` | | 5.2 |
| `encoding_rs` | | 5.2 |
| `html2text` | | 5.2 |
| `unicode-normalization` | | hit marking (`export read --match`) |
| `unicode-width` | | which characters of an HTML body take up room, by the table `html2text` uses |
| `markup5ever` | (the version `html2text` uses) | hit marking: HTML's named character references |

Dev-dependencies: `wiremock`, `assert_cmd`, `predicates`, `tempfile`, and `libc` for the
memory test's peak resident memory (PR 5.2a).

Phase 9's PST reading (section 4.12) adds no dependency: `tempfile` stays a dev-dependency,
since no temporary file is written, and libpff, through Python, checks the reader in place
of `outlook-pst`. No PST crate is a runtime dependency.

The release profile is `lto = true`, `codegen-units = 1`, `strip = true`. `Cargo.toml` declares the
minimum Rust version; local rustup builds and CI use the release pinned in
`rust-toolchain.toml`, raised in its own pull request.

---

## 11. Phased implementation plan

Each PR comes with its tests and documentation, runs the `AGENTS.md` verification set, and
gets an independent review before it opens. A "live check" is run by the maintainer on a test
tenant. Its results go into `docs/api-notes.md` and synthetic fixtures, never as traces. If a
live check a feature depends on cannot be done, the feature is left out of that release.

Order changed on 28 November 2026: PR 4.1 comes next, then PR 5.1 with the body selection of
PR 5.2 and the smallest form of `export read`. PRs 2.5 to 3.2, PR 4.2 and the rest of PR 5.2
follow later. Also on 28 November 2026, the rest of PR 5.2 was split into PR 5.2a (the
admission window and reorder buffer) and PR 5.2b (the report join and the thread options).
Compressed-RTF decompression was left out until an item with only a compressed RTF body turned
up in real data: the maintainer's private export of 31 items had none, and later ones hold
messages attached to mail that do (Observed). Section 4.11, "Body selection", describes it.

### Phase 0: scaffold

**PR 0.1: Skeleton.**
- Scope: `Cargo.toml`, `main.rs`, `lib.rs`, `env.rs`, `cli.rs` with `version` only,
  `error.rs`, `output.rs`, `config.rs`, `redact.rs`, LICENSE and NOTICE, `AGENTS.md`,
  `ci.yml`, `public-data.yml` and the lint. No stubs for later commands.
- Tests: version contract; JSON argument errors; fixture lint; Redactor units.
- Acceptance: CI passes on three operating systems.

### Phase 1: core read paths

**PR 1.1: Credentials and device-code sign-in.**
- Scope: `secrets.rs`, `token.rs`, `auth.rs` (device code, two-resource redemption, id-token
  claims); `auth login`, `auth refresh`, `auth list`, `auth logout`; `--read-only`.
- Also: create `docs/api-notes.md` with the observations already made (section 12.4
  sources, in public form) and this PR's sign-in check. Every later live check appends to it.
- Tests: token endpoint mocks, rotation, `AADSTS65001` on the download resource, claim
  fallbacks, `SecretString`, in-memory store.
- Acceptance: live check of sign-in with both tokens stored.

**PR 1.2: Browser sign-in and provisioning.**
- Scope: `--browser` with PKCE; `contrib/create-purview-app.sh` with dry-run and `--apply`;
  `docs/auth.md`; the `shellcheck` and fake-`az` CI steps.
- Tests: PKCE units; fake-`az` script tests (section 5.2).
- Acceptance: live check that `--browser` works with the loopback redirect, and that the
  script's dry run on a test tenant changes nothing.

**PR 1.3: Transport, trace and `auth status`.**
- Scope: `origin.rs`, `graph.rs` (GET, paging, retry), `routes.rs` (`ReadRoute`, and the
  `WriteRoute` enum with its allow-list test), `trace.rs`; `auth status`. `send_write`
  arrives in PR 2.1.
- Tests: origins, retries, paging, the routes test, trace redaction, the first canary sweep.
- Acceptance: live `auth status`.

**PR 1.4: Read commands, model, polling, and observations.**
- Scope: `model/`, `poll.rs`; `case list`, `case get`, `search list`, `search get`,
  `operation list`, `operation get` with `--wait` (`--check` arrives in 2.3); Ctrl-C;
  `--wrap-untrusted` for case and search fields.
- Live checks, all read-only, recorded in `docs/api-notes.md`:
  - whether `GET` on a search returns `dataSourceScopes`;
  - the three search source reads;
  - `$expand=search` on operations;
  - a missing role gives 403;
  - a `--read-only` session can list and get. This says nothing about actions. (Observed:
    it can, and its token still carried `eDiscovery.ReadWrite.All`, because the identity
    platform grants every consented scope; see `docs/api-notes.md`.)

  The `Location` form is not checked here: an existing operation cannot reproduce the
  original 202 header. PR 2.3 checks it.
- Tests: model, polling, `operation list` refusal. The read flows live in `tests/reads.rs`,
  and the `Poller` tests over a mock Graph in `tests/graph.rs`.
- Acceptance: tables and JSON match the fixtures; the observations are recorded.

**PR 1.5: Download.**
- Scope: `download.rs`, `purview download`, temporary-file publishing, manifest, file names;
  adds `zip` (deflate through `flate2`) for the central-directory check.
- Tests: download flows (section 8.5, item 6), file names, canary sweep.
- Acceptance: live download of an existing estimate file with redirects disabled; whether a
  redirect happened is recorded. (Observed: none; the proxy answered 200 directly. See
  `docs/api-notes.md`.)

**PR 1.6: KQL parser and guard.**
- Scope: `kql/`; `purview kql`; `docs/safety.md` (guard section).
- Tests: the KQL table (section 8.4).
- Acceptance: every v1 bypass from the reviews is a test that now fails the guard.

**PR 1.7: Release pipeline and documents.**
- Scope: `release.yml` with the signing, hardening and protection rules in section 10;
  `.github/scripts/` signing helper and its CI test; `contrib/install.sh` and
  `contrib/resign.sh`; `docs/macos-signing.md`; `docs/troubleshooting.md`; the tap formula PR
  in `aberoham/homebrew-tap`.
- Acceptance: the `release` environment and tag ruleset are in place; a pre-release tag
  builds, signs, notarises and smoke-tests.

**Release v0.1.0** (read-only). Smoke test: `purview version`, `purview --help`,
`purview kql --term orders-api --participant alex@contoso.example`.

### Phase 2: writes

**PR 2.1: Safety framework.**
- Scope: `safety.rs`, `WritePlan`, approval, `ApprovedWrite` and
  `GraphClient::send_write`; `--yes`, `--dry-run`, `--no-write` with `WriteRefused`; the
  write-success envelope and exit 3 JSON; read-only refusal; `naming.rs`.
- Tests: section 8.4 safety; a stub write in tests only proves no POST is sent before
  approval, and that an expired-token dry run refreshes without a Graph write.

**PR 2.2: `case create` and `search create`.**
- Scope: preflight, name checks, the guard on create, the body checks, reconciliation for
  unclear outcomes.
- Tests: flows 1, 2 and 7.
- Acceptance: live creation of a case and a search.

**PR 2.3: Action preflight, `estimate` and estimate parsing.**
- Scope: section 6.4 preflight; section 6.7 concurrency check; `estimate`;
  `operation get --check`; `report/csvread.rs`, `estimate.rs`, `summary.rs`;
  `parse locations`, `parse failures`, `parse summary`; `Collection`.
- Tests: flows 3, 4 and 5; CSV and estimate units.
- Acceptance: a live estimate gives `collection` and failed locations. The live 202's
  `Location` header form is recorded in `docs/api-notes.md`. If it matches neither accepted
  form, the actions stay unreleased until the parser is updated.

**PR 2.4: `report`.**
- Scope: `exportReport` with Teams context on; `collection` from `Locations`; the row-count
  warning.
- Tests: report flow.
- Acceptance: a live small report is downloaded.

**PR 2.5: Observation: report without Teams context.**
- Scope: live check only. Run `exportReport` with no `additionalOptions` and record the
  result. If it works, `--no-teams-context` leaves experimental status for `report`;
  otherwise the flag is removed from `report`.
- Done on 28 November 2026: it worked, and the flag left experimental status for `report`
  (`docs/api-notes.md`, PR 2.5).

**PR 2.6: Observation: close and hold reads.**
- Scope: live check only, on a case created by the tool.
  - Run the three hold reads and confirm they return an empty `value`.
  - Run `POST …/close` and record the status code and body, and the time from `closing` to
    `closed`.
- The PR does not call `reopen`. A case closed by mistake is reopened by hand in the portal,
  outside the tool.

**PR 2.7: `case close`.**
- Scope: preflight, typed confirmation, `--wait`. Holds are refused whenever `value` is not
  empty, so no shape of a non-empty response is needed.
- Tests: flow 8.
- Acceptance: a live close of a case created by the tool.

**Release v0.2.0.** Smoke test:
- the v0.1.0 commands;
- `parse summary` on a bundled synthetic estimate zip;
- `purview --no-write --json case create --topic smoke`, which must exit 1 with
  `error.code` equal to `WriteRefused`, so an argument error cannot pass for a refusal.

If PR 2.6 cannot be completed, v0.2.0 ships without `case close`.

### Phase 3: item report parsing

**PR 3.1: Item reader.**
- Scope: `items.rs`, the dedup aggregation, filters, `parse items` with `--all-rows` and
  `--max-unique`.
- Tests: items units; a 200,000-row generated file in under 10 s (ignored by default).
- Acceptance: on the item reports of the PR 2.4 and PR 2.5 live checks, unique counts,
  copies and distinct locations match an independent Python count. Checked locally and
  reported; nothing is committed. (Changed in PR 3.1: the large report and the earlier
  Python analysis the plan named were not kept.)

**PR 3.2: Profile.**
- Scope: `profile.rs`, `parse profile`, `identity` config, `report --profile`,
  `--wrap-untrusted` on item fields.
- Tests: profile units.

**Release v0.3.0.** Smoke test adds `parse items` and `parse profile` on a bundled
synthetic report zip.

### Phase 4: export and index

**PR 4.1: `export create` and several-part downloads.**
- Scope: the `exportResult` body; downloads of `Items.*.zip` parts; the manifest linking
  report and parts.
- Live checks:
  - `includeReport` without Teams context;
  - `Range` support;
  - whether `downloadUrl` expires (download again after 1 hour and after 24 hours);
  - a download that outlasts its token;
  - compression methods and Zip64 in a real items zip, recorded without contents.
- Conditional deliverable: if the proxy honours `Range`, `download --resume` continues a
  partial temporary file, checked against the final size and SHA-256. If it does not, the
  flag is not added, and `docs/api-notes.md` says so.
- Tests: export flow; a generated 3 GB stream at constant memory (ignored by default);
  resume tests only if `Range` works.

**PR 4.2: `export index`.**
- Scope: `export/join.rs`, `export/index.rs`, and the export zip entry limit.
- Tests: join units and the export fixtures; with a report, partial-failure fixtures give
  exit 4 with the counts; without one, the listing exits 0 (flow 13).
- Acceptance: on the maintainer's private export, every row joins, checked locally.

**Release v0.4.0.** Smoke test adds `export index` on a bundled synthetic export.

### Phase 5: reading message bodies

**PR 5.1: MAPI reader.**
- Scope: `msg/cfbread.rs`, `msg/props.rs`, headers and addresses (no bodies); records the
  `cfb` version and its release date.
- Tests: the property tests from `msggen`.

**PR 5.2: Bodies and `export read`.**
- Scope: `msg/body.rs`, `export/read.rs` with the admission window and reorder buffer,
  `--cut-quoted`, `--thread-dedup`, `--jsonl`/`--json`, the stderr summary, and the refusal
  of terminal stdout.
- Split: the body selection and the smallest `export read` shipped with PR 5.1. PR 5.2a is
  the pipeline (`--jobs`, the window, the reorder buffer), with no change to records; tests:
  flow 12, the memory test, and the same output for every `--jobs`. PR 5.2b is the report
  join (`--report`, `joined` and the CSV fields), `--cut-quoted`, `--thread-dedup`,
  `--body`, `--headers`, the filters, `--entry`, `--immutable-id` and `--force-buffer`.
- Tests: section 8.7 except the Python cross-check; memory test; flow 12.
- Acceptance: on the private export, the failures are no more than `extract-msg`'s and no
  VML text appears, checked locally.

**PR 5.3: CI cross-check.**
- Scope: `tests/scripts/msg-crosscheck.py` (development only; no Python fallback ships), the
  `msg-crosscheck` job, `SKILL.md` guidance on handling
  bodies.
- Tests and acceptance: the section 8.7 cross-check passes in CI.
- The release smoke test that reads generated fixtures belongs to the v0.5.0 release PR;
  the generator here writes the items zip only.

**Release v0.5.0.** Smoke test adds `export read` on a bundled synthetic export, written to
a file.

### Phase 6: old-case inventory (dropped)

Dropped (maintainer, 14 December 2026, section 12.5, question 6): `case list` with `hold
list` and `hold get` (PR 8.1) covers the clean-up of old cases that `inventory cases` and
`inventory holds` were designed for, so neither command, nor PR 6.1's observation of hold
reads at scale, is planned. The phase number is kept so that later phases keep theirs.

### Phase 7: searches over named people and sites

Most searches for data subject access requests name the people and places to search
(issues #15 and #59). The design (searches over named mailboxes, OneDrives looked up in
the directory, and sites, with one plan covering the create and every source request) was
approved on 30 November 2026 after the live check of PR 7.0. PR 7.1 built it; sections 1,
3.5, 4.3, 6.2, 6.3, 6.4, 6.5 and 7.5 describe it as built. It was released as v0.6.0.

**PR 7.0: Observation: named sources.**
- Done on 30 November 2026 (`docs/api-notes.md`, PR 7.0): a search cannot be created
  without a source; sources are added one POST each; a mailbox source replaces the
  tenant-wide mailbox scope and a site source adds to it; a OneDrive is added reliably as a
  site by its URL; a duplicate user source is refused per source type; no hold appeared;
  documents come in item reports and exports in their own layout.
- Done on 1 December 2026 (`docs/api-notes.md`): the user lookup by `mail` and by sign-in
  name, and `mySite`, with the tool's own token under `User.Read.All`; the token carries
  every consented scope whatever the sign-in asked for. From the documentation:
  `holdStatus` values, and no remove method for additional sources.
- Read live after PR 7.1 (`docs/api-notes.md`, "PR 7.1: acceptance leftovers"): a
  duplicate `siteSource` for a SharePoint site is refused with 400, with and without a
  trailing slash; a search with a dozen people, their OneDrives and a site was created
  under one approval, its description was accepted, and its estimate completed with every
  location searched, the Locations subtypes `PrimaryMailBox`, `SystemMailbox`,
  `OneDriveSite` and `Site`, and no comparison warning (Observed). Earlier, in "PR 7.1:
  `--team` with the tool's own build", one named mailbox with no hits was listed in the
  Locations file (Observed).
- Still to read live:
  - an alias lookup, which the tool does not make;
  - what a stored credential's refresh does once its grant gains `User.Read.All`. The
    provider refuses a refresh whose permission set changes (section 4.5), so each
    assigned user is expected to sign in once after the grant changes;
  - which Locations columns identify a named mailbox, a OneDrive and a site;
  - what a duplicate OneDrive `siteSource` does;
  - the portal's Hold policies tab on a case with sources.

**PR 7.1: Sources, preflight and guard.**
- Scope: `WriteRoute::AddSource` and the `AdditionalSource` body; the directory reads and
  what the transport needs for them (a path outside the case routes, possibly a
  `ConsistencyLevel` header and a kept `$count`); `search create --person`,
  `--team`, `--with-onedrive` and `--site`; `search source add`; the ordered-series approval of
  section 6.2; the named shape of the action preflight, the plan snapshot and `recheck`
  (section 6.4), and the location comparison after an estimate; the guard change of
  section 6.3; plans and effects that name sources; `docs/safety.md`, `docs/auth.md`,
  `SKILL.md`, the manual page and `AGENTS.md`. The refresh error that asks for a new sign-in
  names `--read-only` when the stored session is read-only.
- `contrib/create-purview-app.sh` and its fake `az` request `User.Read.All` and `GroupMember.Read.All` for read/write registrations,
  and add `eDiscovery.Read.All` to each Graph grant, so a `--read-only` sign-in needs no
  admin consent (a field test of v0.5.3 needed one). How `CONSENT=tenant`, `READ_ONLY=1`
  and `auth login`'s own scope request treat `User.Read.All` is settled here.
- Tests: the series approval (nothing sent before approval; each request once; a create
  without a usable id stops the series; a failure part way gives exit 4 with per-source
  outcomes and no further request); the preflight shapes, including markers with empty
  lists, a site-only list, an `includedSources` other than `mailbox`, and a list changed
  between plan and send; the directory lookup, including not found, more than one match,
  two flags resolving to one user and no `mySite`; refusals that name `--person #N` or
  `--site #N` and never the value; `tests/write_allow_list.rs` updated for the seventh
  route.
- Acceptance: a live named search with a dozen people, their OneDrives and a site, then an
  estimate whose locations match the intended list, and the case closed.

**PR 7.2: Document readers.** Built: `export index` and `export read` list documents
(section 3.5, "Settled in PR 7.2" under each), and `export document` writes one (section
4.11).
- Scope: `export index` lists `SharePoint/Items/<32 hex>.<extension>` entries and joins
  them to their report rows, and no longer refuses a part because a user's own `.zip`
  document looks like a report package (`refuse_report_files`, which `export read` shares);
  `export read` writes document records with metadata only; `purview export document
  <items.zip> --entry <name> --out <dir>` writes one document to an existing directory,
  as `export attachment` does for attachments (the name chosen by the maintainer on 15
  December 2026; section 12.8). Text extraction from Office files and PDFs is a later
  item.
- Tests: generated exports holding documents, a `.zip` document among them, next to
  `.msg` items.

### Phase 8: holds (designed; PR 8.1, PR 8.2 and PR 8.3 built; PR 8.0b and 8.0c not run)

Issue #61. The maintainer approved writing this design, which was written on 13 December
2026 for review: commands that place a hold on named people, teams and sites, add listed
sources to it, and release a hold in an active case. It is a design for review; only PR
8.1, the read-only `hold list` and `hold get`, PR 8.2, `hold create` and `hold source
add` (its sites, OneDrives and teams ahead of the live checks PR 8.0b and 8.0c, which run
from that build), and PR 8.3, `hold release`, are built. Sections 3.5 (`hold`),
4.3, 5.5, 6.2, 6.10, 7.5 and 12.5 describe it. Phase 8 and phase 9 are independent, and
either may ship first.

**PR 8.0: Observations: holds through Graph.** Live checks only, by the maintainer, each
approved on its own as a dry-run plan, each on its own new case created with `case create`
for that check, and each ending with every hold it placed deleted and its case closed.
Results go into `docs/api-notes.md` with counts and timings only.

- **PR 8.0a: one mailbox (required for PR 8.2 and PR 8.3).** One consenting person's
  mailbox, nothing else. Before the first hold, the mailbox's existing holds are noted (it
  may already be held by another case); the check's holds and their release do not touch
  them. Done in field use of v0.9.0; `docs/api-notes.md`, "PR 8.0a and 8.0d", has
  what was observed, and the items below say which remain.
  - Create a hold policy with no `contentQuery`; record the status code, the answer's
    `status` casing, `isEnabled`, the id's form and whether `createdBy` carries an object
    id. Done: `201`, `status` `pending` in lower case, `isEnabled` `true`, `errors` empty,
    `contentQuery` an empty string, a GUID id, a `createdBy` that names no account, and a
    `Location` header on another host (Observed).
  - Add the mailbox as a `userSource` with the documented body; record the status, the
    answer, and `holdStatus` and the policy's `status` over the next 24 hours (Docs: up to
    24 hours), and whether `Success` comes without `retryPolicy`. Done as far as the first
    minute: `201` with `holdStatus` `applied`, then `notApplied` under a pending policy on
    the next read (Observed). Done for the 24 hours too: about a day after placement the
    policy read `success` with the mailbox `applied` on a read by id (Observed).
  - Read the policy and `userSources`; record the fields a read user source carries
    (`email`, `includedSources`, `siteWebUrl`), so that the effective scope can be read.
  - Whether a description of a few thousand characters holding a hold list is accepted, as
    on a search (Observed, PR 7.1). A short description holding the marker and a one-entry
    hold list came back byte for byte (Observed); the long one remains.
  - Whether a search's `additionalSources` read in the same case shows the held mailbox as
    `applied`.
  - While that hold is in place, one query hold on the same mailbox, in a second case made
    for the check: a date range and one participant, the conditions Purview applies
    reliably (Docs). Record whether a later read echoes `contentQuery` byte for byte (the
    create's answer did, Observed), its status over the same 24 hours, and whether the
    mailbox reads `applied` under both holds at once. Done for the 24 hours: about a day
    after placement the query hold read `success` with the mailbox `applied` on a read by
    id, as the hold with no query did (Observed). The case's hold list gives neither
    hold's status or query (Observed, `docs/api-notes.md`; see `hold list`, section 3.5).
  - Then delete both policies with `DELETE` and no body, the query hold first; record the
    status, whether `Content-Length: 0` is needed, and how long until `GET` on each policy
    answers 404. Close both cases once their hold lists read empty. Done with `hold
    release` (PR 8.3): each release accepted, each policy answering 404 within about three
    to five minutes, the close notice after the second, and the check's case closed with
    `case close`, reading `closed` within a minute (Observed, `docs/api-notes.md`, "PR 8.3:
    releasing a hold"). Whether the length is needed remains Not checked, since a
    release without it was not sent.
- **PR 8.0b: a OneDrive and a site (gates `--with-onedrive` and `--site`).** The same
  person's OneDrive and one site whose owner agrees. Whether the String or the object form
  of `site` is accepted, and whether a read site source carries `site.webUrl` without
  `$expand=site`. Then, in a second case, one query hold on the site alone with one term
  and no date restriction, recording whether Graph accepts it, echoes the query byte for
  byte on its answer and on a later read, and reaches `Success`.
  - Decided by the maintainer, who runs this check (15 December 2026): the date comparison
    below is not run in PR 8.0b, because uploaded files cannot be given past modification
    dates, so known documents on both sides of a cutoff cannot be made. `date>=` and
    `date<=` stay refused in the query of a hold with a site or OneDrive source
    (`HoldQueryRefused`) until a later comparison passes them, and the query hold above
    uses a term alone, which this build accepts.
  - Whether `date>=` and `date<=` narrow a site's documents is a separate, controlled
    comparison over known documents, for a later check. The site's owner places a few documents holding one
    term chosen for the check, some last modified before a cutoff date and some after it, and the
    numbers on each side are written down first. Three searches made by the tool, each
    over the consenting person's mailbox and that site (`search create` refuses a search
    with sites alone, and a site source does not narrow the mailboxes, PR 7.0), take the
    same term: one with no date restriction, one with `date>=` the cutoff and one with
    `date<=` the day before it. Each gets an estimate, and an item report where the site's
    rows show which documents matched. The site's row in each Locations file isolates its
    documents. An operator passes only when the baseline's and that operator's estimates
    and item reports succeed with the site searched in full, the baseline finds every
    known document, and the operator's search finds exactly the known documents on its own
    side of the cutoff; a failure of the other operator's search does not affect it. A count that merely falls
    is not a pass, since it could mean every document was excluded.
  - Each operator is decided on its own: one that passes is accepted in the query of a
    hold with a site or OneDrive source, and one that does not, or is not tested, stays
    refused.
  - Without the source checks, `--with-onedrive` and `--site` are left out of phase 8.
    Without the query hold being accepted, echoed and reaching `Success`, a hold with a site
    or OneDrive source takes no query flags. For each of `date>=` and `date<=` that the
    comparison passes, the plan says so and drops its date warning; each that does not
    pass, or is not tested (both, after PR 8.0b), is refused in the query of a hold with a site or OneDrive
    source (`HoldQueryRefused`), because a file that a restriction cannot match is not
    held.
- **PR 8.0c: a team's group mailbox (gates `--team`, with PR 8.0b, since a `--team` needs
  a `--site`).** With a team whose owners agree,
  whether a group mailbox is accepted as a hold's `userSource` and reads back with the
  group's mail. Without it, `--team` is left out of phase 8.
- **PR 8.0d: a name in two cases.** Two cases, each with a hold of the same name and one
  mailbox, to see whether Graph refuses the second.

**PR 8.1: `hold list` and `hold get`.** Built.
- Scope: `ReadRoute::LegalHold`; `commands/hold.rs` with `--hold-id`, the `<hold>`
  resolution and id pinning, the tightened `HoldId::parse`, `HoldNotFound`,
  `AmbiguousHold`, the effective scope, `src/holds.rs` with the `HoldList` parser (which
  `sourceCheck` needs), `sourceCheck` (with `conflicting`) and `effective` (failing
  closed); `errors`, `email`, `siteWebUrl`,
  `webUrl`, `createdBy`, `lastModifiedBy` and `closedBy` added to `output::UNTRUSTED_KEYS`, and
`output.rs`'s unit test that leaves `createdBy.user.userPrincipalName` unwrapped changed to
expect it wrapped; the manual page. `WriteRoute::ALL` is unchanged. Phase 6, PR 6.3 with
  it, is dropped in favour of these commands (section 12.5, question 6).
- Tests: reads against wiremock, including two holds where one's id is the other's name, a
  GET by id answering another id, `--hold-id` never matching a name, a list entry with no
  id, a list entry whose `displayName` is missing or a number, `HoldId::parse` refusing
  `.` and `..`, a list that stops early, `sourceCheck` giving `conflicting` (not `absent`)
  for a listed mailbox read with `includedSources` `mailbox,site` and for a listed
  OneDrive that only such a source's `siteWebUrl` gives, and `effective` false
  for a hold with no source, a missing or non-string `status`, `errors` absent or not an
  array, an unknown `holdStatus`, a source list that stops early, and an unverified scope; a user source with an unknown `includedSources` value,
  sources with and without `@odata.type` and with a conflicting one, and canary text in
  `errors`, `contentQuery`, `email`, `siteWebUrl`, `webUrl`, `createdBy.user.id` and
  `lastModifiedBy.user.id` under `--wrap-untrusted`, in `hold list`, `hold get` and `search
  get`, with a source's own `id` left unwrapped.

**PR 8.2: `hold create` and `hold source add`.** Built for mailboxes, with or without a
query (PR 8.2, mailbox part): `CreateHold`, `AddHoldUserSource`, `--person`, the query
flags, `hold source add --hold-id --person`. Built ahead of PR 8.0b and 8.0c, whose live
checks run from that build before it merges (the rest of PR 8.2): `AddHoldSiteSource`,
`--site`, `--with-onedrive`, `--team`, `hold source add --onedrive|--team|--site`, the
site-root rule, the site URL and OneDrive allowlists, the rule that `--team` needs a `--site`, the
mail-only query flags and `date>=` and `date<=` refused with a site or OneDrive, and their
tests. Until those checks pass, nothing here marks PR 8.0b or 8.0c done, and every Graph
behaviour they decide stays an Assumption. `decide`'s typed prompt text stays as it
is: it already asks for the case name, so making it a parameter is left to PR 8.3 or
10.2.
- Scope: `WriteRoute::CreateHold`, `AddHoldUserSource` and `AddHoldSiteSource`, with
  `WriteRoute` losing `Copy` and `ALL` becoming `all()` if PR 10.2 has not done it; the `CreateHold` and `HoldSource`
  bodies and `WritePlan::create_hold`; the hold templates' variable check in `check`; the
  holds' own sentence for a person not found; `HoldList` rendering (its parser comes in PR
  8.1); `WritePlan::add_hold_source` and the generic constructor's refusal of hold routes;
  the typed series
  (`SeriesEntry`, `Bound`, route-specific outcomes) and the error-text suppression for the
  hold routes; `naming.hold_name`, `naming.hold_description`
  and `{case_short}`; the two-step check of the hold's description (`check`, then
  `plan`); the site-root rule for `--site`; the create result's exit-4 reasons; the
  effects and warnings of section 6.10; typed confirmation of the
  case name, with `decide`'s prompt text made a parameter if PR 10.2 has not done it; `HoldNameInUse`,
  `HoldNotAddable`, `HoldChanged`; the query flags on `hold create` (without the guard's
  refusal, `--allow-generic` or `--agreed-term`), the `query` entry of `HoldList`,
  `sourceCheck.query`, `QueryChanged`, and the query warnings; `HoldQueryRefused` for
  `itemclass:` and for the mail-only query flags on a hold with a site or OneDrive; the
  hold routes' answers read for the id and never their `Location`; the `date` comment in
  `src/kql/lexer.rs` aligned with section 6.3's wording (the portal's Date condition, not
  a documented keyword property); the rule that `--team`
  needs a `--site`; `docs/safety.md`, `SKILL.md` (a
  "Holds" section replaces "Never place holds"), the manual page and `AGENTS.md`.
- Tests: no write before approval and each request once; a create without a usable id
  stops the series; a
  failure part way gives exit 4 with per-source outcomes; refusals name `--person #N`, never
  the value; Graph's error text from a hold source request is not shown; the series digest;
  a search description with a site-only list still refused by `sources::find`, and a hold
  list never read as a search's; a `--site` that is a subsite or under another managed
  path refused before sign-in; `HoldNameInUse`'s check refusing a hold list entry whose
  `displayName` is a number; a list marker in `--description`, `--requester` or a
  template refused in `check`, and one rendered from a template refused in `plan` before
  the hold list is read; the create's result exiting 4 for `status` `Error`, missing, not
  a string and unknown, `isEnabled` false, non-empty `errors`, a `holdStatus` that is
  `partial`, missing, not a string or unknown, and a `notApplied` source under `status`
  `Success`, and 0 for `Pending` with sources `applying` and `notApplied`; a query hold whose
  plan shows the query and its warnings, a keyword query given the stronger warning and a
  date-and-participant query not, a term under `NOT` and a `subject:` restriction given
  it too, `to:`, `cc:` and `bcc:` not; `itemclass:` in `--kql` refused before sign-in with
  `HoldQueryRefused`, and `--exclude-copilot` and `--only-copilot` unknown to `hold
  create`; `--participant`,
  `--exclude-from`, `--kind`, `--since` and `--until` refused with a `--site`,
  `--with-onedrive` or `--team`, and `--term` and `--kql` accepted with the file warning; a
  query the guard would call generic accepted, an echo
  that differs exiting 4 with `QueryChanged`, and an empty-string echo of no query
  accepted; `{hold}` bound from the create's body with a `Location` header on another host
  never requested; a source answer reading `applied` and the read after it `notApplied`
  reported from the read, by `hold create` and `hold source add` alike; `hold source add`
  reading the policy again after its `201` and exiting 4 for a policy disabled, its query
  changed or a source removed between approval and that read; `--team` without
  `--site` refused before
  sign-in; a `--site`
  outside the site URL allowlist, a `%2F` among them, refused by `hold create` and `hold source add`; `hold source add` refusing a disabled hold, a hold whose
  query is not the one its list records (a query added, removed or changed), a
  `conflicting` source, and a directory entry changed after approval; the route count in `src/routes.rs`'s
  unit tests (`the_write_routes_are_exactly_the_twelve_posts_and_the_release`,
  `all_lists_every_variant_once`) and in the doc comment of `tests/write_allow_list.rs`
  updated for the three hold `POST` routes, with `DELETE` only for the release.
- Ships after PR 8.0a. `--with-onedrive`, `--site` and `--team` were built on the branch
  first, so that PR 8.0b and 8.0c run from its release build. The maintainer decided on
  15 December 2026 to merge and release them ahead of those checks' read-back stages
  (whether each source reaches `applied`, and the query hold on a site), after one hold
  with a mailbox, a team's group mailbox, a OneDrive and a team site was placed from that
  build, each source answered `201` and read back present (Observed, `docs/api-notes.md`,
  "PR 8.0b and 8.0c"). If the later reads show behaviour these docs do not describe, a
  point release changes the rule. What Graph does after placement stays Not checked until
  then, and each plan says so. Query flags on a hold with a site or OneDrive source ship
  under the same decision, with the plan's warning, until PR 8.0b's query hold on a site
  shows whether it is accepted, echoes its query and reaches `Success`; in such a query,
  `date>=` and `date<=` are refused, since PR 8.0b does not run the date comparison
  (decided by the maintainer, 15 December 2026), until a later comparison over known
  documents on both sides of a cutoff passes that operator.

**PR 8.3: `hold release`.** Built, with the scope and tests below. The live acceptance check
is done: in field use of v0.9.0, `hold release --yes --expect-digest --wait` released the
two holds PR 8.0a's check left in place, a query hold and then the hold with no query; each
release was accepted, each policy read 404 within about three to five minutes, the close
notice named `case close` after the second, and `case close --wait` then closed the check's
case, which read `closed` within a minute (Observed, `docs/api-notes.md`, "PR 8.3:
releasing a hold"). The acceptance is complete. A later release, of the four-source hold
that PR 8.0b and 8.0c placed, was accepted while the policy read `error`, and the policy
read `pending` before its 404 (Observed, the same section). Whether Graph needs
`Content-Length: 0` on the release remains Not checked: the tool sends it, and a release
without it was not sent.
- Scope: `WriteRoute::ReleaseHold` and `WriteMethod`; the one `.delete(` in `send_write`;
  the allow-list test change of section 4.3, with `DELETE` counted in `routes.rs`'s
  production code only; `WritePlan::release_hold`; `--hold-id`; the marker shown for
  information; the replacement warning, shown whenever the case holds another hold; the
  plan's tenant text under `output::UNTRUSTED_KEYS`; the subject digest computed inside
  `WritePlan::release_hold`; `requires_digest` and `ApprovalSettings::expected_digest`
  checked in `safety::decide`, with `NotApplied::DigestRequired` (code
  `ConfirmationRequired`, its message naming `--yes` with `--expect-digest`); the route
  count in `src/routes.rs`'s unit tests and `tests/write_allow_list.rs`'s doc comment
  updated for one more route, the only `DELETE`; typed confirmation of the hold name, by id when the name shows as
  nothing; the recheck; `Poller::until_gone` and its error rules; the unclear-outcome read;
  `case close`'s `CaseHasHolds` message naming `hold release --hold-id=<id>`, ids capped at ten
  and shell-quoted; the close notice after three complete reads; `docs/safety.md`,
  `SKILL.md`, the manual page and `AGENTS.md` (its rule becomes "no `PATCH` or `PUT`; one
  `DELETE`, the release of a hold policy").
- Tests: the allow-list test's new samples; nothing sent without the typed name, and
  nothing under `--yes` or `PURVIEW_YES=true` without a matching digest, at a terminal or
  not; a hold without the marker released like any other; a source
  added between plan and recheck refuses with `HoldChanged` (a change after the recheck is
  not tested, since it cannot be seen); a scope that cannot be established refused; the
  wait ends only on 404, continues on 429 and 5xx, and ends with exit 1 on 403; an unclear
  outcome reads once and never resends; the replacement warning shown for another hold
  that reads `Success` and enabled; and canary text in the hold's `displayName`,
  `description`, `contentQuery` and `errors` and in each source's `email`, `siteWebUrl`
  and `site.webUrl`, wrapped in the dry-run plan's `preflight` under `--wrap-untrusted`.
- Acceptance: on a new case created for the check, a hold on one consenting person's
  mailbox, placed with `hold create`, read back with `hold get`, released with `hold
  release --wait`, and the case closed with `case close`. The
  acceptance covers changes visible at the recheck only.

**Release:** the next minor version after the PR that completes the phase.

### Phase 9: PST export (PR 9.1 and PR 9.8 built; PR 9.0 not done; the reading PRs being built)

Issue #60. The maintainer approved writing this design, which was written on 13 December
2026 for review: `export create --format pst`. Section 3.5 (`export create`) and section
7.5 describe it. PR 9.1 built `--format` in report-only mode, since PR 9.0's live check has
not been done; sections 3.5 and 7.5 describe it as built.

**PR 9.0: Observation: a PST export made by the tool.**
- Scope: live check only, on a small named search in a case created for the check, with a
  test build that sends `exportFormat: pst` and the tool's `additionalOptions`, with and
  without Teams context.
  - Whether Graph accepts the body.
  - The files `exportFileMetadata` lists, their names and sizes.
  - Whether the report part's rows still count one exported item each, and whether its
    `Locations` file gives `collection` as for `.msg`.
  - Where Teams items go (the observed PST export not made by this tool put a transcript in the `Items.`
    part).
  - For the reading design of section 4.12 (issue #212), from the downloaded parts and
    without parsing any message in the tool: the compression method of each `.pst` entry
    (stored or deflated), each `.pst`'s header version (Unicode or ANSI) and crypt method,
    how many `.pst` files each mailbox fills, the folder layout, whether items carry
    `PidTagInternetMessageId` (and whether contents tables carry it as a column) and
    recipient rows `PidTagSmtpAddress`, whether an item's Internet message ID is written
    exactly as the report's `Internet message ID` column writes it (compared in the
    development tool, published as the share that match, not a count), what a mail row's
    `Target path` holds after the `.pst` name (its shape only, never a value), how often
    an Internet message ID repeats inside one `.pst` and whether the rows of one such key
    agree in every field either reader shows, selects or filters on, `immutableId` apart,
    and whether copies of one key in one `.pst` share one Immutable ID (all as ratios),
    whether
    Teams items or Copilot conversations appear inside a `.pst`, and with which classes.
    These are read with a development-only tool, such as libpff's `pffinfo`, outside the
    published tree.
- Covered so far by a review set's PST export made through Graph (`docs/api-notes.md`, "PR
  10.0: two exports of a review set"): the compression method, the header version and crypt
  method, the folder layout, that each message has an id written as the report's, the
  `Target path` after the `.pst` name, recipient addresses, and where Teams messages go. A
  search's export may differ, so these are checked again here.
- Records each result in `docs/api-notes.md` as ratios or orders of magnitude, never the
  live counts, which stay in the maintainer's private notes (the rule on
  measurements at the top of this document; `AGENTS.md`).

**PR 9.1: `export create --format` (built, report-only mode).**
- Scope: the flag, `ExportFormat`, the plan line, `is_content_part`, the `PstPart` message
  (`pst_export`), `export attachment` opened through `export::index::Parts` with both
  refusals, `--max-items` and `--max-size` refused with `--format pst` until PR 9.0, the manual page and `SKILL.md`. If PR 9.0 has not
  confirmed the rows, `--format pst` downloads the report part only and exits 4 with
  `ItemsNotDownloaded`, through `ItemsGate::report_only` and `VolumeUse::ExportSize`.
- Tests: the body serialises `pst` only with the flag; `Keep::NoItems` refuses a `PSTs.`
  part; in report-only mode, with a latest estimate whose count and the `volume` ratio would
  allow every part, the mock download origin receives a request for the `Reports-` part
  only, never for a `PSTs.` or `Items.` part, and the command exits 4 with
  `ItemsNotDownloaded`; with `volume.export_items_per_estimated_item` invalid in
  `config.json`, a report-only PST export is not refused for it and still downloads the
  report part; `export attachment` refuses a PST part before reading an entry; `export index` and
  `export read` still refuse a PST-shaped zip with `PstPart`, with the new message.

Reading PST parts (issue #212, section 4.12; designed 13 December 2026, building decided 29
December 2026, section 12.5, question 13). The changes listed at the top of section 4.12 and
section 4.13 take the place of any line below that differs.

**PR 9.2: Prototype, outside the published tree (done with past exports; `docs/api-notes.md`).**
- Scope: a private prototype reads the PR 9.0 export's `.pst` files with `outlook-pst`
  1.2.0 (through `read_from`, patched locally for the deadlocks of section 4.12) and with
  libpff, and compares item counts, keys and properties. It measures, on that export and
  on a generated multi-gigabyte PST, the reader thread's throughput and the peak resident
  memory, and checks the join of section 4.12 against the report.
- Records ratios and orders of magnitude only in `docs/api-notes.md`, never live counts.
  Its result
  decides whether phase 9 reads PSTs at all, and with which reader.

**PR 9.3: PST reader (`src/pst/`).**
- Scope: the read-only reader of section 4.12 (NDB, LTP and the messaging subset, Unicode
  only, bounded walks and budgets, owned `Send` values), `tests/support/pstgen.rs`, and
  `outlook-pst` as an exact-pinned dev-dependency. No command changes.
- Tests: each `pstgen` case gives the expected properties; every hostile case of section
  4.12 (a block repeated on one path and across sibling branches, a `cLevel` that does not
  decrease, a folder that contains itself, a heap identifier met twice, a declared size
  past a budget) ends as an item error, `pstUnsupported` or `PstUnreadable` within a time
  limit, never a hang, abort or panic, and no allocation exceeds the budget charged;
  well-formed generated files in `outlook-pst`'s comparison subset read the same through
  it.

**PR 9.4: `export index` on PST parts (built).**
- Scope: the stored-entry window and the temporary file, with its per-platform handling
  (question 2 of section 4.12), the walk that lists items without bodies, `item`,
  `folder`, `itemClass`,
  `itemSize` and `itemDelivered`, the key pre-scan and the scoped Internet message ID
  join with `keyCopies`, the agreement rule, PST rows grouped before repeated paths are
  counted, `JoinAmbiguous`, `JoinKeyMissing`, `ItemsTooLarge` and `PstUnreadable`; the PST
  refusal removed
  from `export index` only, with the message, plan warning and documents of section 4.12's
  "Refusals that stay" updated, the Clap help included. The manual page and `SKILL.md`.
  `folder` and `itemClass`
  join `output::UNTRUSTED_KEYS`. Under `--json`, `export index`'s warnings wait for the
  document, as `export read`'s do.
- Tests: a stored and a deflated `.pst` give the same records apart from `compressedSize`,
  and each record's sizes are those of its own container's entry; a stored entry with a data
  descriptor is read, and a seek outside its window is refused; on Unix the temporary
  file has no name once writing starts, and a failed unlink stops the run; the `scratch/`
  directory is refused through a link, and so is a linked data directory root; tests set
  `Env`'s data root and never touch the user's; a decompression past the limits makes
  that `.pst` `PstUnreadable`; two items with one key in distant folders both join its
  row with `keyCopies` 2 and exit 0, while rows of one key that disagree exit 4 with
  `JoinAmbiguous`; the transcript
  part of a PST export is refused alone, through the manifest and through `--report`, and
  skipped with a warning beside a `PSTs.` part, its rows counted as a skipped part's and
  the run exiting 0; `--wrap-untrusted` wraps `folder` and
  `itemClass`; a `.pst` that fails mid-walk exits 4 with `PstUnreadable` after the
  earlier records; two PST rows of one key with the same `Target path` both join and are
  not counted as repeated; rows of one key differing only in `immutableId` join with
  `immutableId` `null`; an item whose property context passes the budget in the pre-scan
  is listed unjoined and exits 4 with `ItemsTooLarge`, and a readable copy of the same key
  gives `keyCopies` 1; a PST of more than 10,000 items under `--json` without
  `--force-buffer` is refused with only the error document on stdout and nothing on
  stderr, from an input that also raises a warning.

**PR 9.5: `export read` on PST parts (built).**
- Scope: PST items through the window, workers and reorder buffer of section 4.11, the
  record additions of section 4.12 (`keyCopies` among them, beside `copies`), `--item`,
  `catch_unwind` on the reader thread,
  `TooManyItems`; the PST refusal removed from `export read`, with the texts of section
  4.12's "Refusals that stay" updated (the `PstPart` message, `PST_WARNING`,
  `docs/safety.md`, the Clap help, the manual page, `SKILL.md`) and the stderr advice.
- Tests: rows of one key differing only in `immutableId` give `immutableId` `null`, and
  `--immutable-id` with either ID, or both together, selects their items with no
  `SelectionUnmatched`; a copy whose key the pre-scan cannot read, skipped by `--item`,
  raises the short-count warning beside its selected sibling's `keyCopies`; byte-identical output for `--jobs 1` and `--jobs 8`, with and without
  `--thread-dedup`, including duplicate keys in distant folders; the record keys are the
  same for `.msg` and PST items; the stderr list of items with an error shows no `.pst`
  entry name, and its advice names no `export attachment` command for a PST item; a
  panic injected on the reader thread gives `PstUnreadable` or `pstItemUnreadable`;
  `--item` with no or two `--entry` is refused; a PST of more than 10,000 items under
  `--json` without `--force-buffer` exits 1 with only the error document on stdout and
  nothing on stderr; the `PstPart`
  message test; the PST
  memory test of section 4.12 (ignored by default).

**PR 9.6: `export attachment` on PST parts (built, with PR 9.11).**
- Scope: `--item` and the item budget, the PST file name and `item` in the result; the
  remaining PST refusal removed, with the texts of section 4.12's "Refusals that stay",
  the Clap help included.
- Tests: two items of one `.pst` whose first attachments have one type are written to
  two files; `--item` is refused for a `.msg`; a part whose name has no number after
  `PSTs.` writes `pst-000-…`, and a second such part into one `--out` is refused, not
  overwritten; `export read`'s stderr advice gives the PST form with `--item`; the
  `PstPart` message test.

**PR 9.7: CI cross-check (built).**
- Scope: `tests/scripts/pst-crosscheck.py` (development only), a CI job that runs it on
  generated PSTs, and the release smoke test reading a generated PST export.

**PR 9.8: `export create --include-partially-indexed` and `--advanced-indexing` (built,
pending its live check).**
- Scope: issue #60's remaining part, as section 3.5 ("Partially indexed items") describes
  it: the two flags, `ExportOptions` and `PartiallyIndexed`, the size rule of `review-set
  add --include-partially-indexed` in the plan and the recheck, the plan's line and
  warnings, and the echo check after the export (`action::ExportEcho`). Section 12.5,
  question 11 placed it after PR 9.0; it was built before PR 9.0, with the plan's Not
  checked warning.
- Tests: without the flags, the body's bytes and the plan's digest are those recorded
  before `--format`; the body with each flag; `--advanced-indexing` alone refused before
  any request; the size compared with and without the flag, and an estimate without
  `unindexedItemsSize`; the recheck's `VolumeUnchecked`, `TooLarge` and `SearchChanged`;
  the low-default warning only where the default limit applies; the echo accepted as a set
  `includeReport` alone read back as `unknownFutureValue` or left out as verified; with
  `advancedIndexing` too, either shape as unverified, and another `additionalOptions` as mismatch, each
  downloading the report part only (exit 4, `ItemsNotDownloaded`); another criteria or
  location, a `none` member included, refused with nothing downloaded; a failed,
  `submissionFailed` or unknown-status export not checked and listing items within the
  limits, with no items request; `--no-download` with options unverified or mismatched,
  exit 4; `sent` in the `--no-wait` and deadline documents; `optionsEcho` from `operation
  get --check`.
- Live check, not done: the list under "Live check" in section 3.5, recorded in
  `docs/api-notes.md` as ratios and shapes only.

The PRs of section 4.13, each with tests of every state it adds:
- **PR 9.9: entries by layout.** `kind`, documents and items with friendly names, nested files
  below `SharePoint`; `export document` writes them under a name of the tool's own.
- **PR 9.10: accounting.** `ContentNotUnderstood`, `ItemsNotExported`, and `RowsUnjoined` and
  `PartMissing` in `export read`, with and without a filter.
- **PR 9.11: attached messages**, in `.pst` and `.msg` (built, with PR 9.6).
- **PR 9.12: Teams transcripts** (built).
- **PR 9.13: several exports**, `--dedup` and `heldIn` (built).
- **PR 9.14: the procedure for a data subject access request** in `SKILL.md` (built).
- **PR 9.15: `export create`'s options** (built, pending its live check), with the plan's Not checked warning. Live
  check: a small named search exported with them, beside PR 9.0's. `--format pst` stays
  report-only until both pass.

### Phase 10: review sets (designed; PR 10.1 built)

Issue #62. The maintainer decided on 14 December 2026 that review sets are in scope, since
the tenant's cases already hold review-set operations (Observed, from `operation list`;
which client started them is not recorded there; section 3.5, "Review-set commands"). Phases 8, 9 and 10 are independent of each other. Each write PR
follows the rules of phase 2: a reviewed design (this one), the allow-list test,
`docs/safety.md`, `SKILL.md` and the manual page.

**PR 10.0: Observations: review sets through Graph.** Live checks only, by the maintainer,
each approved on its own as a dry-run plan, in a new case made for the check with `case
create`, and closed at the end. A review set cannot be deleted (Docs), so it stays in that
closed case. Results go into `docs/api-notes.md` as ratios, orders of magnitude and shapes
only.
- Create a review set; record the answer, the id's form and whether `createdBy` carries an
  object id.
- Add a search made by the tool (a narrow one over one consenting mailbox) with
  `itemsToInclude: searchHits`, once without and once with `messageConversationExpansion`,
  and once with `searchHits,partiallyIndexed`; record the body shape Graph accepts for
  `search` and for the two-valued `itemsToInclude`, the `Location` header's form and host
  (a hold's named another host, Observed, PR 8.0a), the operation's fields
  (`reportFileMetadata`, `createdBy`) and whether its report files lie on the download
  host of section 4.7.
- Read both the `reviewSet` and the `search` relationships of each add operation, with and
  without `$expand`, and record which give the ids the add sent.
- Export the review set as `msg` and as `pst`; record the `Location` header (the
  documented example lies outside `/v1.0/security/cases/`), `exportFileMetadata`, the file
  names and sizes, the summary and load files' columns, and the folder layout of the
  content.
- List the review set's queries, and read the export operation's `reviewSet` with and
  without `$expand`.
- Covered so far by `docs/api-notes.md`, "PR 10.0 (partial)": the create (answer, id form,
  `createdBy`); the adds (all accepted with `202`; the two-valued `itemsToInclude`
  succeeded, and `linkedFiles,messageConversationExpansion` on an email-only search finished
  `failed`; the `Location` header's form and host, the operation's fields and its report
  file's host); and the add operation's `reviewSet` and `search`, which read `null` while it
  runs, are absent once it finishes, and were refused with `400` with `$expand`, `$select`
  and a type-cast path. The `search` body shape is not recorded there. It also records an
  export's `202` and its `Location` (Graph's origin, under `/v1.0/security/cases/`). "PR
  10.0: two exports of a review set" there records the export operations' completion, fields
  (no `reviewSet`), files and report layout, and the content parts of the `pst` export, and
  "PR 10.2" an add with `messageConversationExpansion` that succeeds. Not yet covered: the
  layout of the `msg` export's content part, and a list of queries that holds any. PR 10.0
  is not done.

**PR 10.1: `review-set list` and `review-set get`.** Read-only. Built.
- Scope: `ReadRoute::ReviewSets`, `ReviewSet` and `ReviewSetQueries`; `ReviewSetId`; the
  `<review-set>` resolution (`outputName` is already in `output::UNTRUSTED_KEYS`); the manual
  page, `SKILL.md`.
- Tests: a list that stops early; two review sets where one's id is the other's name; a
  GET by id answering another id; canary text in names, descriptions, saved queries and an
  export's `outputName` under `--wrap-untrusted`.
- As built: `review-set get` adds no `operations`, since `docs/api-notes.md` records no
  PR 10.0 observation that an operation's `reviewSet` or `search` can be read. So
  `tests/review_sets.rs` has no `outputName` canary; the key is wrapped wherever it
  appears, and `tests/reads.rs` covers it on export operations in `operation get` and
  `operation list`. No PR is assigned yet to add `operations` to `review-set get` and its
  canary after PR 10.0.

**PR 10.2: `review-set create` and `review-set add`.** Built: both commands, the two routes
and the tests below. Its live acceptance check ran in field use of the tool built from
`main`, on one consenting mailbox, and is complete apart from closing its case
(`docs/api-notes.md`, "PR 10.2: two adds to a review set"). It settled:
- the `search` body shape: `{"search": {"id": …}, "itemsToInclude": "searchHits"}`, with
  and without `additionalDataOptions`, was accepted with `202` and a `Location` that
  passed section 4.4's rule (Observed);
- the operation read: the canonical route built from the header read the operation,
  and each add reached `succeeded` (Observed);
- the echo: with no `additionalDataOptions` sent, Graph echoed `"0"`, a string, which the
  operation check refused until it was made the empty set; with
  `messageConversationExpansion` sent it echoed that; `itemsToInclude` echoed
  `searchHits` (Observed);
- `messageConversationExpansion` alone succeeded (Observed);
- the report file: one per add, a zip by name (`Reports-…-AddToReview-….zip`), whose
  `size` in `reportFileMetadata` is not its length but about the search estimate's
  indexed size; the file was about 5% of it (Observed). The download that compared the
  two failed, so an add's file now takes `Content-Length` as its length;
- Teams context: the `--teams-context` add listed every item of the `--no-teams-context`
  add of the same search plus about 1.3% more, mostly Teams messages, some mail and one
  meeting, and none only in the add without it (Observed, by item id). So
  `messageConversationExpansion` gives Teams context, and `--teams-context` stays.

Settled after PR 10.2: an add's items files are named `Items_1-<date>.csv`, not
`Items_N_*.csv` (Observed), and the report reader now takes `Items_N-*.csv` too, so
`parse` reads an add's report given by its path. Found by ids, an add's files are still
never read as a search's report.
- Scope: `WriteRoute::CreateReviewSet` and `AddToReviewSet`, their typed plans,
  `WriteRoute` losing `Copy` and `ALL` becoming `all()` (`ReviewSetId` holds a `String`,
  as `HoldId` does) and `decide`'s prompt text made a parameter of the plan, each only if
  PR 8.2 has not done it, since phases 8 and 10 may land in either order; the action
  preflight and size check on the search, the Teams context choice, typed confirmation of
  the review set's name for `add`, the flags of `report` that apply (`--allow-generic`,
  `--agreed-term`, `--allow-large`, `--reason`, `--no-wait`, the timing flags,
  `--no-download`, `--out`, `--expect-digest`), the recheck with the estimate read again
  and the size check repeated (`SearchChanged`, `ReviewSetChanged`), `after_send` over
  `addToReviewSet` operations with section 4.4's `Location` rule, the `evidence_files` rule for adds,
  reconciliation, `ReviewSetNameInUse`; Graph's message dropped from `review-set
  create`'s errors, with `without_graph_text`'s fixed wording made route-specific;
  `operation::stopped`'s output extended with what was sent (the review set and search
  ids, unwrapped like every validated id, and the `itemsToInclude` and
  `additionalDataOptions` sent); `docs/safety.md`, `AGENTS.md`'s write allow list
  and the allow-list test, which gains two `POST`s.
- Tests: no write before approval and one request after; a search that fails the
  preflight (scope, sources, guard) refused; `--include-partially-indexed` with no
  `unindexedItemsSize` refused with `VolumeUnchecked`, and `--allow-large` without
  `--reason` refused; on a tenant-wide search, a generic query refused without
  `--allow-generic`, and on a search with verified named sources the same query accepted
  without it (`Override::Named`, section 6.4); a size check that blocks at the recheck
  refusing with `TooLarge` or `VolumeUnchecked` before `SearchChanged`, and a newer estimate
  within the limit refusing with `SearchChanged`; `--no-wait` and the deadline giving a
  `submitted`, unverified result with `operation get --wait --check`, the review set and
  search ids sent and the options sent; a 4xx answer to `review-set create` whose message holds a canary name
  or description keeping its code and status with a fixed message, and a 5xx giving
  `WriteOutcomeUnknown` with its fixed reason, with no canary in stdout or stderr;
  Ctrl-C during
  `--after-running` reporting nothing sent, Ctrl-C during the download reporting a verified
  operation with `operation get --check`, an echoed `additionalDataOptions` of `"0"`
  accepted without Teams context and refused with it, an add's file whose body is
  shorter than its `size` downloaded with `declaredSize` while an export part or
  estimate file with the same mismatch is refused, and `operation get --check` on an
  add showing its `reviewSet` and `search` ids when Graph gives them and `null` with
  `relationships: "unread"` when it does not; a duplicate
  operation blocking the plan; an unusable `Location`, one on another host included,
  exiting 1 with `UnexpectedLocation`, the `operation list` command and nothing fetched or
  read; a duplicate add that starts between the plan and the recheck, a newer estimate,
  and a review set renamed after approval each refusing with nothing sent; an operation of
  another action, of another `createdBy`, created before the window, with other options,
  or carrying another review set or search, exiting 1 with `UnexpectedLocation` and
  nothing downloaded; an operation whose relationships are `null` or absent verified with
  `relationships: "unread"`; an unclear outcome giving candidates with the fixed note that
  they cannot be told apart by review set or search;
  canary text in the review set's and search's names, the query and a named source's
  address and URL in the plan under `--wrap-untrusted`, none in a plain string line;
  candidates listed by id, status and date only; the Teams context flags
  required; `parse` and `case record` never reading an add's file as a search's report
  by ids, while `parse` reads it by its path.
- Gate: PR 10.0 had to show, for an add, a `202` whose `Location` header passes section
  4.4's rule, and a read of the operation. Both were observed (`docs/api-notes.md`, "PR
  10.0 (partial)"); the notes did not record the route of that read, and the acceptance
  check showed it was the canonical route built from the header (Observed, PR 10.2). PR 10.0 also found the operation's `reviewSet` and `search` unreadable in
  every way tried, and the maintainer chose the weaker operation check of section 3.5 on
  15 December 2026 (section 12.6, question 8), and settled questions 1 to 4 and 6 of
  section 12.6 as designed the same day. So PR 10.2 can be built now.
  Its acceptance is two live adds made by the tool and verified, in a case made for the
  check: one with `--no-teams-context` and one with `--teams-context` on a search that
  includes Teams items. Together they settle the remaining Assumptions: the `search` body
  shape, the route of the operation read, what an add echoes for `additionalDataOptions`
  when none is sent, whether `messageConversationExpansion` alone succeeds, and whether
  the report file is a zip. That `messageConversationExpansion` gives Teams context is
  accepted only if the `--teams-context` add's report file lists conversation items that
  the `--no-teams-context` add of the same search does not; otherwise `--teams-context`
  is left out of `review-set add` until it can be shown.

**PR 10.3: `review-set export`.** Built: the command, the route (fourteen in
`WriteRoute::all()`), `WritePlan::export_review_set`, `ReviewSetFilling`, the operation
check, the evidence rule and the report-only download, in
`src/commands/review_set_export.rs`, with `tests/review_set_exports.rs` and the replay flow
`review-set-export`. Not done: whether `export index` and `export read` read a review-set
export, which stays Not checked (section 3.5, "As built"), and the command's first live
run, which settles the Assumptions named there.
- Scope: `WriteRoute::ExportReviewSet`, the export body, the active-case and duplicate
  checks, the unfinished-add check (`ReviewSetFilling`), Graph's message dropped from the
  export request's errors (a fixed export wording), `operation::stopped`'s output given the
  `outputName` sent, the three stages of "Stopped early", the recheck (`ReviewSetChanged`
  for a renamed set), the flags (`--no-wait`, the timing flags, `--no-download`, `--out`,
  `--expect-digest`), section 4.4's `Location` rule (the compliance form stays refused,
  since PR 10.0 observed the `/v1.0/security/cases/` form), the operation check
  (`contentExport`, export detail, `outputName`, `createdBy`, the creation window, and
  `reviewSet` when Graph gives one, else `relationships: "unread"`), the evidence rule for its summary and load files, report-only downloads
  until a count can gate the content, `AGENTS.md`'s write allow list and the allow-list
  test, which gains one `POST`, and, from PR 10.0's files, whether `export index` and
  `export read` read a review-set export.
- Tests: a closed case refused; a duplicate export blocking the plan; an unfinished add to
  the same review set, or one whose review set cannot be read, blocking the plan and the
  recheck, waited out by `--after-running` and not overridden by `--allow-concurrent`; a review set renamed
  after approval refused; a `Location` outside the accepted forms exiting 1 with
  `UnexpectedLocation` and nothing fetched or read; an operation of another action,
  output name, `createdBy` or review set, or created before the window, exiting 1 with
  `UnexpectedLocation` and nothing downloaded; one whose `reviewSet` is `null` or absent verified with `relationships:
  "unread"`; an unclear outcome giving candidates from
  the recheck's window, marked by `outputName`, listed by id, status and
  date only, with `outputName` never in the error; `--no-wait` giving a `submitted`,
  unverified result with the `outputName` sent under its untrusted key; a `5xx` answer to
  the export `POST` whose message holds a canary `outputName` giving `WriteOutcomeUnknown`
  with its fixed reason and no canary anywhere in stdout or stderr, and a 4xx refusal
  keeping its code and status with a fixed message; the deadline, Ctrl-C during the wait
  and Ctrl-C during the download each giving its stage's result and resume command, with
  a canary `outputName` wrapped under `--wrap-untrusted` in those stopped documents too; and
  `operation get
  --check` on an export showing its `reviewSet` id (or `null` with `relationships:
  "unread"`) and `outputName`; canary text in
  another export's `outputName` in the plan under `--wrap-untrusted`;
  content parts never fetched as evidence.
- Ships only after PR 10.0 shows, for an export, a read of the operation by the
  canonical route to completion, `outputName` echoed byte for byte, `createdBy` with an
  object id, and the files and layout the evidence rule needs. All are now observed
  (`docs/api-notes.md`, "PR 10.0 (partial)" for the `202` and a `Location` that section
  4.4's rule accepts, and "PR 10.0: two exports of a review set" for the rest), apart from
  the layout of a `msg` export's content part. A count of failures leaves out the rows
  `Skipped` only because an attachment stays in its email. An unreadable `reviewSet` no
  longer stops it (section 12.6, question 8).

**PR 10.4: saved queries and tags (in v1.0).**
- Scope: `WriteRoute::CreateReviewSetQuery` and `ApplyTags`, `review-set query create`
  with the query flags, and `review-set tag`, with `AGENTS.md` and the allow-list test.
  The maintainer put it in v1.0 on 15 December 2026 (section 12.8). It needs a reviewed
  design of its own, written after PR 10.3, and a live check of both routes first.

---

## 12. Risks and open questions

### 12.1 Trace-only claims and their gates

No design decision depends on these. Each one either has a live gate, or is handled in a way
that does not depend on whether the claim is true. The table says which:

| Claim (Observed (trace)) | How the design copes | Gate |
|---|---|---|
| `Location` uses `ediscoverycases('…')/operations('…')` | parser accepts key and path forms | PR 2.3 live (the first new action) |
| Operation lists had no `nextLink` | paging handled anyway | none: handling is independent of the claim |
| `percentProgress` only 0 or 100 | shown as a hint only | none: handling is independent of the claim |
| Export download URLs lack `?downloadType=Report`; `FolderType: Packages` | diagnostic display only | none: handling is independent of the claim |
| Timestamps with seven fractional digits | RFC 3339 parser accepts them | none: handling is independent of the claim |
| Counts null while running | all counts optional | none: handling is independent of the claim |
| `exportFormat: "pst"` on `exportReport` | action comes from `action` only | none: handling is independent of the claim |
| `description: null` on export operations | description is optional | PR 2.4 live (override reason) |

### 12.2 Not yet observed

1. Search `GET` fields and source reads (PR 1.4). Actions stay refused without them.
2. `$expand=search` on operations (PR 1.4). Without it, duplicate warnings stay
   case-wide.
3. `eDiscovery.Read.All` reach. PR 1.4 checks list and get. Whether actions would be
   accepted is not tested, because the tool refuses them under a read-only session.
4. Redirects on download. PR 1.5 saw none for an estimate report; export parts are not
   checked until PR 4.1.
5. Exports without Teams context: settled. Observed for an item report (PR 2.5): Graph
   accepted `exportReport` with no `additionalOptions`, and the report held one row per
   estimated item, with fewer Teams rows and the same number of mail rows. Observed for an
   item export in field use of v0.7.1: `exportResult` with `additionalOptions: includeReport`
   succeeded and its report held about one row per estimated item.
6. Case close and hold reads on a case with holds. Observed for a case with no holds or
   custodians (PR 2.6): each hold read answered 200 with an empty `value`,
   `@odata.count: 0` and no `@odata.nextLink`; `POST .../close` with `Content-Length: 0`
   returned 204 with an empty body and no `Location` header, and the first read, seconds
   later, already showed `closed`, so `closing` was not seen. Without `Content-Length` the
   POST got 411.
7. Throttling: no 429 seen. POSTs are never retried, so a 429 on a write is reported, not
   repeated.
8. Failure-state shapes: `failed`, `partiallySucceeded`, `submissionFailed`, `resultInfo`.
   Synthetic fixtures are marked Assumption.
9. `Range` support, URL expiry and long downloads (PR 4.1).
10. Zip64 and compression methods in large exports. One small export is observed in
    `docs/api-notes.md` (PR 4.1); a multi-gigabyte one is not.
11. Numbering of `Items.1.NNN` parts. Only `.001` has been seen.
12. Teams message bodies in `.msg` form, HTML or text (PR 5.2).
13. Whether the Summary date format follows locale.
14. Hold reads at scale and case types beyond Premium. PR 6.1 was dropped with phase 6;
    no planned command depends on them.
15. Case delete. Graph v1.0 documents none: the Microsoft Learn page for it returned 404.
    No delete call has been made. The tool does not implement delete.
16. Which report column or `.msg` property identifies a Teams conversation, for a
    conversation key and `--context` (backlog item 1, part B2), and how many Teams records
    `--match` leaves `unchecked`. On the 31 mail items, `PidTagConversationId` is filled on
    every item with 8 distinct values (Observed, counts only).
17. Inactive mailboxes (#78): settled as far as the tool goes. A search over every mailbox
    listed none; Graph accepted one as a `userSource` and read it back, and estimates of
    a search whose only source it was found no item and listed no Locations row, though
    an Exchange Online read outside the tool counted items on the order of 10^5 in that
    mailbox, which Exchange listed as a shared mailbox (Observed, `docs/api-notes.md`), so
    the tool cannot search one (Derived). Not checked: the items' dates, an inactive
    mailbox that was a user mailbox, item reports and exports of such a search, and
    whether the Purview portal's search of it uses a route Graph v1.0 offers.
18. Holds created through Graph (phase 8, PR 8.0a to 8.0d): the create's answer, whether
    sources added after the create are applied without `retryPolicy`, the fields a read
    hold source carries (the effective scope depends on them; a site's URL is shown inline
    only in one example), how long a description a hold accepts, what a search source read
    shows for a held mailbox, and the `DELETE`'s answer, its need for `Content-Length` and the time
    until the policy reads 404 (PR 8.0a); which `site` form a hold accepts (PR 8.0b);
    whether a group mailbox is accepted (PR 8.0c); whether a duplicate name in another case
    is refused (PR 8.0d, now Observed: 409 `Conflict`); whether a query hold's `contentQuery` is echoed unchanged on a
    later read (PR 8.0a), and how a hold applies a query to a site (PR 8.0b). All are Docs
    or Assumption today, apart from what PR 8.0a observed in field use of v0.9.0: the
    create's answer (`201`, `status` `pending`, `isEnabled` `true`, an empty `errors`, a
    GUID id, an empty-string `contentQuery` when none was sent and a given one echoed byte
    for byte, a `createdBy` that names no account, and a `Location` header on another
    host); a user source's `201` answer reading `applied` before a read showing
    `notApplied`; a user source's own `id`, which is not the user's object id; and a short
    description with a hold list echoed byte for byte; a source's `holdStatus` read
    `applied` within ten minutes with no retry; a search source over a held mailbox reading
    `0`; and a name used by a hold in another case refused with 409 `Conflict`
    (`docs/api-notes.md`, "PR 8.0a and 8.0d"); and the `DELETE`'s answer and the time until
    the policy reads 404 ("PR 8.3: releasing a hold"), its need for `Content-Length` still
    Not checked.
19. A PST export made by the tool (phase 9, PR 9.0): whether Graph accepts the tool's body
    with `pst`, the parts it lists, how many `.pst` files a mailbox's mail fills with the
    tool's body (no `splitSource`), and whether report rows still count exported items.
    One such export not made by this tool is Observed (section 3.5, `export index`). For
    reading PSTs (section 4.12): the compression method of `.pst` entries, the header
    version and crypt method, the folder layout, whether items carry
    `PidTagInternetMessageId` and recipient rows `PidTagSmtpAddress`, the shape of a row's
    `Target path` inside a `.pst`, and whether Teams items and Copilot conversations
    appear inside a `.pst`. A review set's export showed all of these but Copilot
    conversations (`docs/api-notes.md`, "PR 10.0: two exports of a review set").
20. An export of partially indexed items made by the tool (PR 9.8, built): whether Graph
    accepts `exportCriteria: searchHits,partiallyIndexed`, with and without
    `advancedIndexing`; what the operation echoes for `exportCriteria` and
    `additionalOptions` without `Prefer: include-unknown-enum-members`; and what partially
    indexed items add to the report's rows and the items parts (section 3.5).

### 12.3 Risks

- **Leavers' inactive mailboxes are out of reach.** A search over every mailbox listed
  none, and estimates over one added as a source found no item and listed no Locations
  row (Observed, #78), so the tool cannot search one (Derived). The tool's results
  therefore do not cover the inactive mailbox of a person whose account was deleted, and
  no location row shows that it is missing. Copies of that person's mail held in other
  searched mailboxes are not affected. `--person` refuses such an address with a sentence
  that points to the Purview portal, and `SKILL.md` tells an agent to say so to the
  requester.

- **The guard is a heuristic over a narrow grammar.** Some legitimate queries need the
  config lists or a reasoned override. Some broad hyphenated terms pass. Queries written in
  the portal with syntax outside the subset cannot be run through the tool at all. That is
  deliberate, and `docs/safety.md` says so.
- **An unclear write outcome is left to the user.** Without automatic replay, a timeout on a
  POST means the user has to look at the candidate list and decide. This is slower but
  cannot create duplicates by itself.
- **Data on disk.** Zips, traces and `export read` output hold colleagues' and outside
  senders' messages. The defaults are 0700 directories outside repositories, warnings, and a
  refusal to write bodies to a terminal. Encryption at rest is left to the operating system.
- **Untrusted text.** Subjects, names and bodies come from outside. The defences are
  sanitising and `--wrap-untrusted`.
- **Undocumented quirks may change.** The handling for the list's action label,
  `size: 0`, the placeholder date and report `exportFormat` is tolerant, and keeps raw JSON.
- **Our own MAPI reader** may miss property variants that `extract-msg` handles. The
  mitigations are per-item errors and the cross-check against `extract-msg` in CI and on a
  private export.
- **Test-tenant access.** Every live check needs a tenant where the maintainer may create
  cases. Without one, those checks happen in a production tenant, in cases made for the
  purpose and closed afterwards. That needs the organisation's approval and lies outside
  this repository.
- **Holds keep data that would otherwise be deleted (phase 8, designed).** A hold placed by
  the tool keeps every item in its sources, including what users delete, until it is
  released (Docs). A forgotten hold keeps personal data past its retention period. The
  mitigations are `hold list`, `case close`'s refusal while holds remain, and
  `SKILL.md`'s rule that holds are for preservation a requester asked for in writing.
- **Releasing a hold can lose data for good (phase 8, designed).** Once no hold keeps it,
  content may be permanently deleted by retention (Docs; the delay hold is an Assumption for
  a deleted policy). The mitigations are one hold per run, typed confirmation of the hold
  name, a digest of the hold as read under `--yes`, the recheck after approval, and a plan
  that names the whole effective scope. Graph offers no conditional delete, so a source
  added after the recheck is released too. The tool releases any hold in an active case,
  since the tenant's administrators are trusted (section 3.5). A release by mistake cannot be undone by the tool or the portal.
- **The tool's first `DELETE` (phase 8, designed).** The allow list grows from `POST` only to
  one `DELETE` route. The method is fixed per route in an exhaustive `match`. The source
  test allows the word `DELETE` only in the production code of `src/routes.rs`, at most
  twice, and one `.delete(` call only in `GraphClient::send_write` (section 4.3).
- **A hold may report success late or not at all (phase 8, designed).** Graph says a hold may take up to 24
  hours (Docs), and a source added after the create may need a retry (Not checked). The
  result never claims content is held; it shows `status` and `holdStatus` as read.
- **Code copied from `entra`** (`secrets.rs`, `output.rs`, parts of `auth.rs`) will drift
  over time. A shared crate is not a goal here; each `AGENTS.md` names the other repository
  as the source.

### 12.4 Sources

- The maintainer's private API notes, 2026-11-25 (Observed), including the item export
  section.
- The raw traces of the same day, read for shapes only (Observed (trace)).
- The private Python prototype and token helper (Prototype).
- The private operating skill.
- A prior read-only hold inventory, which informed phase 8.
- `aberoham/ms-entra-cli` v0.6.0.
- Microsoft Learn (Docs).

Nothing specific to an organisation from these sources appears in this document.

### 12.5 Questions for phases 8 and 9 (designed, not built)

Each was a decision the design made provisionally. The maintainer settled all eighteen on
14 December 2026; each answer follows its question, and the design text above follows the
answers.

1. An effective `--yes` on `hold release` approves only with a matching `--expect-digest`,
   at a terminal or not, and the release digest covers the hold and its effective scope as
   read, not only the request (section 3.5). Both are stricter than every other write.
   Keep both?
   Settled (maintainer, 14 December 2026): keep both. Release is the one write that can let
   content be deleted, and the cost is one dry run first.
2. `hold create` sends no `contentQuery` and refuses the query flags, so every hold holds
   all content in its sources. Is a query-based or date-bounded hold needed, and if so, with
   which check in place of the guard?
   Settled (maintainer, 14 December 2026): build query and date holds in PR 8.2. `hold
   create` takes `search create`'s query flags; the query is built and parsed by `src/kql`,
   but the generic-query refusal does not apply, since broad is the safe direction for a
   hold; the plan says that content outside the query is not kept (except partially
   indexed items, and locations where more than five holds apply), and warns more strongly
   when the query relies on keywords; `hold source add` compares the hold's query with the
   digest its list records (section 3.5). PR 8.0a adds one query hold.
3. `--team` on a hold holds the group mailbox only. The team's SharePoint site, which holds
   channel files, is held only when given with `--site` (Docs say both are needed). Should
   the tool look the site up (a new directory read and permission), or require `--site`
   with every `--team`?
   Settled (maintainer, 14 December 2026): require `--site` with `--team`. A `hold create`
   that names a team and no site refuses before sign-in (section 3.5); no directory read or
   new permission is added.
4. `retryPolicy` is out of phase 8 unless PR 8.0a shows sources stay unapplied without it.
   If it is needed, is a `hold retry` command acceptable as another body-less `POST`?
   Settled (maintainer, 14 December 2026): decide after PR 8.0a. If sources stay unapplied
   without a retry, a `hold retry` command, one body-less `POST`, is acceptable as its own
   reviewed addition. PR 8.0a: a source read `applied` within ten minutes with no retry sent
   by this tool (Observed), so no `hold retry` is built.
5. Removing one source from a hold is out of scope; a wrong hold is replaced by creating
   the correct one, then releasing the old. Is that acceptable for the requesters, given
   that a mistaken source then stays held until the release?
   Settled (maintainer, 14 December 2026): accept. A mistaken source stays held until the
   old hold is released, which errs on the side of keeping content.
6. `hold list` and `hold get` replace PR 6.3's `inventory holds`. Should `inventory cases`
   still ship, or does `case list` with `hold list` cover the clean-up it was for?
   Settled (maintainer, 14 December 2026): drop it. `case list` with `hold list` and `hold
   get` covers the clean-up of old cases; phase 6 is dropped (section 11).
7. Release requires an active case. Should the tool also release holds in a case that is
   closing or closed, or leave those to the portal? Docs say closing turns holds off.
   Settled (maintainer, 14 December 2026): no. Holds in a case that is closing or closed
   are left to the portal.
8. `naming.hold_name` defaults to `Hold {case_short} {utc_date} {utc_hhmm}Z`. Is that the
   name the tenant's hold reporting should show?
   Settled (maintainer, 14 December 2026): accept the default; `naming.hold_name` changes
   it.
9. `--format pst` downloads only the report part until PR 9.0 confirms the rows. Is a PST
   export useful to the operator without the tool downloading its mail, or should phase 9
   wait for PR 9.0?
   Settled (maintainer, 14 December 2026): keep the report-only rule, as shipped in v0.9.0,
   until PR 9.0. The report alone gives counts and locations. Since 29 December 2026 the rule
   waits for PR 9.15's live check too.
10. `PstPart` stays an error (exit 1, before any record is written), as shipped in #119 and #123. A
    comment on #60 asked for exit 4. Keep exit 1?
    Settled (maintainer, 14 December 2026): keep exit 1. Nothing was read, so exit 4, which
    means incomplete, would mislead.
11. `--include-partially-indexed` (issue #60) is left out of phase 9. Should it be the next
    item after it?
    Settled (maintainer, 14 December 2026): yes, after PR 9.0, since what partially indexed
    items add to a report is not observed. Changed by the maintainer's decision of 15
    December 2026: build it now, before PR 9.0, as PR 9.8, with a plan warning that what
    they add is Not checked.
12. If PR 8.0a shows that a mailbox held by the case's hold reads `holdStatus: applied` on a
    search's `additionalSources`, the action preflight (section 6.4) will refuse every named
    search over a held person. Should it then accept `applied` for a source that a hold in
    the same case holds, or should holds and named searches stay in
    separate cases?
    Settled (maintainer, 14 December 2026): if PR 8.0a observes `applied`, accept it on a
    search source that a hold in the same case holds, so that one investigation keeps its
    hold and its searches in one case (section 6.10). PR 8.0a observed `0`, not `applied`,
    on a search source over a mailbox the case's hold had applied, and an estimate over it
    succeeded (Observed), so the preflight needs no change and refuses nothing new.
13. Reading PST parts (section 4.12, issue #212): build it at all, and with which reader?
    The design recommends a read-only reader of our own (`src/pst/`), with `outlook-pst` as
    a development-only check, because `outlook-pst` 1.2.0 can deadlock, overflow its stack
    or exhaust memory on hostile input, which `catch_unwind` cannot contain (Derived, from
    its source). The alternative is to wait for a release that fixes those faults and pin
    it. Not building keeps `PstPart` and its advice to export again with `--format msg`.
    PR 9.2's prototype informs the choice.
    Decided (maintainer, 29 December 2026): build it, with the reader of our own. Teams that
    answer data subject access requests export PST files, and past ones were available to
    measure. The settlement below is the earlier one.
    Settled (maintainer, 14 December 2026): run PR 9.0 and the PR 9.2 prototype first, then
    decide whether to build. A `.msg` export is already read by every local reader, so PST
    reading pays off only if those show a reason to prefer PST. If it is built, it uses the
    reader of our own, not `outlook-pst` 1.2.0.
14. The PST interface proposed in section 4.12: `item` (the node identifier as 8
    hexadecimal digits) and `folder` in every record, `null` for `.msg`; `--item` on
    `export read` and `export attachment`; the exit-4 reasons `JoinAmbiguous`,
    `JoinKeyMissing`, `PstUnreadable` and `TooManyItems`, the item error
    `pstItemUnreadable`, `--item`'s rules, the
    `pstUnsupported` cause, and the `export index` keys `itemClass`, `itemSize` and
    `itemDelivered`, `keyCopies` in both readers' records, `ItemsTooLarge`; `export
    index` opening every `.pst` to list its items.
    Are these the right names? Should `export index` also offer a form that lists `.pst`
    entries without opening them, should it gain `--max-entry-bytes` rather than a
    built-in 64 MiB item budget, and should the readers accept a `.pst` file extracted by
    hand?
    Settled (maintainer, 14 December 2026): accept the names; no form that lists `.pst`
    entries without opening them; `export index` keeps the built-in 64 MiB item budget and
    gets no flag; a `.pst` extracted by hand is not accepted.
15. A deflated `.pst` is decompressed into a temporary file (unlinked before writing on
    Unix; named until closed on Windows, where an abrupt stop can leave it) in `scratch/`
    under `Env`'s data directory root (the platform's own in production), ignoring
    `defaults.data_dir`, since `export read` and
    `export attachment` read no `config.json`. Is that the right place,
    or should it be beside the zip, or the system's temporary directory? And what built-in
    limit on one PST's size should apply? No value is proposed: none has been measured.
    Not built (29 December 2026): a compressed `.pst` is `PstUnreadable` until an export
    shows one (section 4.12, "Status"). The settlement below holds if it is ever needed.
    Settled (maintainer, 14 December 2026): `scratch/` under `Env`'s data directory root,
    as designed. The size limit stays open: PR 9.2 measures one and proposes a value; until
    then it is an Assumption.
16. Copies of one message in one `.pst` (items sharing an Internet message ID) all join
    the first row of that key, with `keyCopies`; none joins (`JoinAmbiguous`) only when
    the rows of that key disagree in a field either reader shows, selects or filters on,
    `immutableId` apart (Assumption, until PR 9.0 measures how often keys repeat and
    whether copies share an Immutable ID). The stricter alternative makes every repeated
    key ambiguous, which would make most real mailboxes exit 4. An item or row with no
    Internet message ID cannot join (`JoinKeyMissing`). `export index` exits 4 for any of
    them, items or rows, as it does for unjoined entries and rows today; `export read`
    exits 4 only for such items, and counts such rows in its summary, as it does for rows
    without an item (section 3.5). Is the copies rule acceptable, and should items
    without a key be reported without making the run incomplete?
    Changed on 29 December 2026 by what past exports showed (section 4.12, "Status").
    Settled (maintainer, 14 December 2026): accept the copies rule, Assumption until PR
    9.0. `export index` keeps exiting 4 for items and rows without a key, as for any
    unjoined entry or row.
17. ANSI PSTs are refused as `pstUnsupported`, on the Assumption that Graph writes Unicode
    PSTs. Accept that unless PR 9.0 finds an ANSI file?
    Every `.pst` in the past exports was Unicode (Observed).
    Settled (maintainer, 14 December 2026): accept, unless PR 9.0 finds an ANSI file.
18. In the PST export first observed, a Teams transcript came as HTML in the `Items.` part,
    outside any `.pst`. Reading those transcripts is outside section 4.12. Should it be a
    separate issue?
    Decided (maintainer, 29 December 2026): transcripts matter, so read them (section 4.13).
    The settlement below is the earlier one.
    Settled (maintainer, 14 December 2026): a separate issue, raised only if PR 9.0 shows
    that transcripts matter.

### 12.6 Questions for phase 10 (review sets; `create` and `add` built in PR 10.2, `export` in PR 10.3, the other writes designed)

Each was a decision the design made provisionally. The maintainer settled questions 1 to
4 and 6 to 8 on 15 December 2026; each answer follows its question. Question 5 was
settled for PR 10.3, which is built report-only.

1. `review-set create` requires `--name`. Should it have a `naming.review_set_name`
   template instead, as searches and holds do?
   Settled (maintainer, 15 December 2026): as designed. `--name` stays required.
2. `review-set add` asks for the review set's name typed at a terminal, or `--yes`,
   because an add cannot be undone. Is that the right approval, or is the ordinary
   `Apply? [y/N]` enough?
   Settled (maintainer, 15 December 2026): as designed. The name is typed, or `--yes`.
3. `itemsToInclude` is `searchHits` unless `--include-partially-indexed` is given. Is that
   the right default for a review set?
   Settled (maintainer, 15 December 2026): as designed.
4. `--teams-context` maps to `messageConversationExpansion` (Observed to add Teams context
   in PR 10.2's acceptance check). Is
   the required choice between the two flags right for review sets, as it is for `report`?
   Settled (maintainer, 15 December 2026): as designed. One of the two flags is required.
5. `review-set export` downloads only its summary and load files until PR 10.0 shows the
   layout and a count to compare the content with. Is a report-only export useful until
   then?
   Settled (maintainer, 22 December 2026): yes, for now. The export is built report-only: content parts
   are never downloaded by it, and the run exits 4 with `ItemsNotDownloaded` and the
   `download` command.
6. Any review set in an active case may be added to or exported, whoever made it, as for
   holds (section 3.5, "Whose hold"). Keep that?
   Settled (maintainer, 15 December 2026): as designed.
7. Should PR 10.4 (saved queries and tags) be built at all, and when?
   Settled (maintainer, 15 December 2026): yes, in v1.0 (section 12.8).
8. If PR 10.0 finds that an add's `reviewSet` or `search`, or an export's `reviewSet`,
   cannot be read, should the operation check fall back to weaker evidence (the action,
   `outputName` and a creation time after the `POST`, with the files left undownloaded),
   or should the command stop being built? The design today stops with
   `UnexpectedLocation`, which would end every run that waits with exit 1.
   Settled (maintainer, 15 December 2026): the weaker check, to be refined after field
   use. PR 10.0 found an add's `reviewSet` and `search` unreadable in every way tried
   (Observed), and so unreadable through Graph v1.0 (Derived); an export's
   record has no `reviewSet` (Observed), and the same check applies to it. Section 3.5
   describes the check: the operation the tool's own `Location` names, of the action sent, created by the
   signed-in account no earlier than five minutes before the end of the recheck, with
   the options or `outputName` sent,
   and any relationship Graph does give equal to the one sent. An add's report file is
   downloaded, since it lies on the download host (Observed). What is lost: after an
   unclear outcome, or for an operation id the operator gives `operation get --check`,
   the tool cannot say which review set or search an add used.

### 12.7 Deferred past v1.0

- **Separate read-only and read-write app registrations** (issue #146). Deferred by the
  maintainer on 14 December 2026; nothing in the interface changes. A read-only sign-in
  still records `access: read-only` and refuses every write before sign-in, and
  `contrib/create-purview-app.sh` with `READ_ONLY=1` still makes a registration whose Graph
  permission is `eDiscovery.Read.All` alone.
- Reading PST exports was listed here on 15 December 2026 and is being built since 29
  December 2026 (issue #212, sections 4.12 and 4.13). It is not a condition of v1.0.

### 12.8 Scope of v1.0

Set by the maintainer on 15 December 2026. v1.0 is released when every item below is
built, or has been dropped by the maintainer after its live check. Items that need a live
check say so; the maintainer runs each one, approved as a dry-run plan, in a case made for
the check.

- Everything built at v0.9.0, and the work merged since.
- **`hold release`** (PR 8.3). Its live acceptance check is done: it released the holds
  that PR 8.0a's check left in place, and the check's case was then closed
  (`docs/api-notes.md`, "PR 8.3: releasing a hold").
- **Holds on sites, OneDrives and teams** (the rest of PR 8.2). Gated on the live checks
  PR 8.0b and PR 8.0c.
- **Document readers** (PR 7.2). The command that writes one document out of an export
  is `purview export document <items.zip> --entry <name> --out <dir>`, modelled on
  `export attachment`: it writes into an existing directory that is not a link, creates
  the file new at 0600 and never replaces one (named by the maintainer, 15 December 2026).
  The layout was observed in PR 7.0 (`docs/api-notes.md`). Built in PR 7.2.
- **`export attachment` writes every kind** (the maintainer's decision of 15 December
  2026), as `export document` does, with its origin marker, caution and warnings; the
  extension comes from the kind found, else from the attachment's name under the narrow
  rule, else none (section 4.11). Built.
- **Shortcuts and themes written with no extension** (the maintainer's decision of 15
  December 2026): `export attachment` and `export document` write shortcuts, themes and
  search or library descriptions (`untrusted_file::FOLDER_KINDS`, fourteen kinds) with no
  extension,
  since a folder view acts on them merely by showing them (section 4.11). Built.
- **Review sets, all of phase 10**: `review-set create` and `review-set add` (PR 10.2,
  with the weaker check of section 12.6, question 8; built, its live acceptance check
  not yet run), `review-set export`
  (PR 10.3, built report-only; not yet run against a tenant), and saved
  queries and tags (PR 10.4, gated on
  its own design and live check).
- **`NEAR` and `ONEAR` in search queries** (issue #127). `NEAR(n=N)` is built, on
  searches with named sources only, after a live check showed Graph accepting it in a
  named search and its estimate counting less than the `AND` of its operands (Observed;
  that it is a subset is Derived; `docs/api-notes.md`, "Issue 127"; section 6.3). `ONEAR` is still refused: it is
  gated on its own live check. The local half, `export read --near`, is built.
- **A stable Teams conversation key** (issue #85). Gated on observing which fields the
  item report and the `.msg` items fill for group chats, chats with a topic and channel
  posts; one-to-one chats are recorded in that issue.
