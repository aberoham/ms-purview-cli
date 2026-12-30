# AGENTS.md

## Repository purpose

This repository builds `purview`, a Rust command-line interface (CLI) that
drives Microsoft Purview eDiscovery (Premium) through Microsoft Graph v1.0:
cases, tenant-wide mailbox searches and searches over named sources,
estimates, item reports and exports, holds on named sources, review sets,
downloads, and offline parsing of the resulting zips.

`docs/SPEC.md` is the design and the phased plan. Each pull request
implements one item of its section 11 and nothing from later items. Today
the binary has `purview version`, `purview auth login` (device code, or
`--browser`), `auth refresh`, `auth status`, `auth list` and `auth logout`,
`case list`, `case get`, `case record`, `case create`, `search list`, `search get`,
`hold list`, `hold get` (with `--hold-id`), `hold create` (with `--person`,
`--with-onedrive`, `--team`, `--site` and the query flags), `hold source add`
(with `--hold-id` and one of `--person` (with `--onedrive`), `--team` and
`--site`), `hold release` (with
`--hold-id`, `--wait` and `--expect-digest`),
`review-set list`, `review-set get` (with `--review-set-id`),
`review-set create` (with `--name`), `review-set add` (with
`--review-set-id` and the Teams context choice), `review-set export` (with
`--review-set-id`, `--name` and `--format msg|pst`),
`case close`, `search create` (with `--person`, `--team`, `--with-onedrive` and
`--site`), `search source add`, `estimate`, `report`, `export create` (with
`--format msg|pst`, `--include-partially-indexed`, `--advanced-indexing` and
the six flags of `ExportExtras`, `--html-transcripts` to `--split-by-location`), `export index`, `export read`,
`export attachment`, `export document`,
`operation list` and
`operation get` (with
`--wait` and `--check`), `download`, `parse locations`, `parse failures`, `parse coverage`,
`parse summary`, `parse items`, `parse profile`, `kql`, and the global options `--verbose`, `--timeout`,
`--trace` and `--wrap-untrusted`. `case create`, `case close`, `search create`,
`search source add`, `hold create`, `hold source add`, `hold release`,
`review-set create`, `review-set add`, `review-set export`,
`estimate`, `report` and `export create` are the write commands so far; they
run through the safety
framework (`src/safety.rs`) with `--yes`, `--dry-run` and `--no-write`. Do not add
stubs for commands that a later pull request owns.

The tool places a hold only through `hold create` and `hold source add`, on
named sources (people's mailboxes and OneDrives, teams' group mailboxes and
sites), releases one only through `hold release` (one named
hold policy per approved plan, whose digest covers the hold as read), and
never changes a hold's query or description or removes a single source
(`hold list` and `hold get` only read). It
creates a review set only through `review-set create` and adds to one only
through `review-set add` (a search that passes the action preflight and the
size check, with the review set's name typed or `--yes`), exports one only
through `review-set export` (downloading its report files only), never
updates or deletes a review set or removes an item from one
(`review-set list` and `review-set get` only read), never deletes or reopens a case, and sends a Purview write only after a plan has been approved
(`docs/SPEC.md` section 6). Keep it that way unless a change introduces a
reviewed design.

`docs/SPEC.md` phases 8 (holds: place, with or without a query, add listed
sources, release), 9 (`export create --format pst`) and 10 (review sets:
list, create, add a search, export) are such designs, written for review.
PR 8.1 (`hold list` and `hold get`, read-only), PR 8.2 (`hold create` and
`hold source add`, with or without a query; its sites, OneDrives and teams
built ahead of the live checks PR 8.0b and 8.0c, which run from that build,
placed and read back present in field use, while what Graph does after
placement stays Not checked until they finish; released ahead of them by
the maintainer's decision of 15 December 2026), PR 8.3 (`hold release`), PR 9.1 (`export create --format`), PR 9.8 (`export create --include-partially-indexed`
and `--advanced-indexing`), PR 9.15 (the flags of
`ExportExtras`, report-only with `--format pst`), PR 10.1 (`review-set list` and `review-set get`,
read-only), PR 10.2 (`review-set create` and `review-set add`, with
its live acceptance check) and PR 10.3 (`review-set export`, not yet run
against a tenant) are
built, and so are reading PST exports and accounting for everything an
export holds (`docs/SPEC.md` sections 4.12 and 4.13); the live checks PR 8.0b
and 8.0c and PR 10.4 are not done. Until a pull request implements one, the
rules in this file describe the tool. When the live
checks PR 8.0b and 8.0c pass or change a rule, change this paragraph, the
write allow list below and `SKILL.md`'s "Holds".

## Public repository data rules

This is a public repository. Never log or commit access tokens, refresh
tokens, device codes, tenant ids, application (client) ids, organisation
names, domains, internal URLs, naming policies or real mailbox, case or
search data, in code, fixtures, docs, commit messages, issues, issue
comments or pull request descriptions.

- Use placeholders such as `<tenant-id>` and `<application-client-id>` in
  documentation.
- Tests use only synthetic data: `contoso.example` and `fabrikam.example`
  addresses, globally unique identifiers (GUIDs) of the form
  `00000000-0000-4000-8000-0000000000NN`, and operation ids such as
  `aaaaaaaa…0001`.
- Fixtures are written by hand from documented shapes, or from the key names
  and types of a trace. Recorded traces are never copied into fixtures, even
  redacted.
- Review history, private API notes and prototypes live outside the
  published tree. `docs/reviews/` must not exist in the working tree.

The public-data lint, `tests/fixture_lint.rs`, enforces these rules on
`tests/`, `docs/`, `contrib/`, `src/`, `.github/ISSUE_TEMPLATE/`,
`README.md`, `SKILL.md`, `AGENTS.md`, `CHANGELOG.md`, `CONTRIBUTING.md` and
`SECURITY.md`. It refuses GUIDs that are neither synthetic nor allowed
Microsoft constants, email addresses outside `*.example`, URLs whose
normalised host and path are not an allowed pair, absolute paths into a
home directory, files it cannot read as UTF-8 text, and `docs/reviews/`.
Each line is also checked percent-decoded and with JSON's `\/` undone. A
maintainer can add private terms or path fragments of their own through a
file outside the repository named by `PURVIEW_LINT_DENYLIST`, one term per
line. The report gives file, line, column and rule but never the matched
value, because CI logs are public; a deny-list finding gives the term's
line in that file, and a path containing a term is withheld. The lint runs
in `.github/workflows/public-data.yml` on every pull request and every push
to `main`, including changes to Markdown and `docs/` alone.

Test inputs that must fail the lint are joined from pieces at run time, so
that the test files pass their own scan.

Issues, issue comments and pull request descriptions are published as soon
as they are posted, and the public-data CI job does not scan them. Write
each one to a file first, check it with
`PURVIEW_LINT_FILES=<file> cargo test --test fixture_lint -- --ignored`,
and post it with `--body-file`. Separate several files with `:` (`;` on
Windows), and quote paths that hold spaces; in PowerShell, set
`$env:PURVIEW_LINT_FILES` first. The check fails when the variable is unset
and on an empty entry. It catches what the rules above catch, and the
terms in `PURVIEW_LINT_DENYLIST`. It does not catch bare domains,
organisation names or tokens unless the deny-list holds them, nor the
following, so leave them out by hand:

- Counts at tenant scale: locations searched, mailboxes, cases, or item
  totals of a real search. Write ratios or orders of magnitude, or leave
  the number out.
- A field test's date, search window, run sequence or durations, when
  they tie it to one piece of work. Write "in field use" and the version.
- Generated names that hold a time (`report <date> <time>Z`), and real
  hostnames, chat topics and subjects, even when they hold no address.
- What an investigation was about, or who was in it.

## Python is for development only

The shipped binary is Rust only and never needs Python; a user of
`purview` is not expected to have it, so no feature may depend on a
Python script at run time. A contributor is expected to have a modern
Python environment with `uv`: development scripts (such as the `.msg`
cross-check against `extract-msg`, the fake `az` and the signing-helper
test) may use Python. A script that needs a third-party package runs
through `uv run` with it pinned; one on the standard library alone may
run with `python3`.

## Architecture

- `src/main.rs` is the entry point. It sets the panic hook
  (`panics::install`), then builds the tokio runtime and runs
  `cli::execute` on it.
- `src/cli.rs` holds the Clap tree, dispatch and the top-level printer.
  `execute_with(Env, args) -> Outcome` runs a whole command in-process; it
  is `#[doc(hidden)]` and exists for tests. It checks a read command's
  arguments (`ReadCommand`) before sign-in, then signs in and hands the
  command a `commands::Session`. A write subcommand is checked into its
  `WriteCommand` (flags trimmed; blank text, or a control or invisible
  character, refused; the query built) and handed to `write_command`.
  `checked_query_flags` and `built_query` are the query checks of
  `search create` and `hold create`: each raw `--term`, `--participant`
  and `--exclude-from` checked with `check_sent_text` (free text: no
  token-shaped word or special space, `commands::unshown`, a web
  address allowed and shown redacted, as for every flag and rendered
  name or description sent) and `check_query_shown` (strict, a web
  address refused too) by flag and
  position before building, `--kql` trimmed and checked as `KqlText` says (`Strict`,
  `sent_text`, for `hold create`; `Separators`, `sent_query_text`, which
  keeps tabs and line breaks inside, for `search create`), then
  `check_query_shown` on `--kql`, and the built query, both checks, under those flags' names. `purview kql` builds its query without
  them and prints `--kql` as given.
  A write resolves a `<case>` or `<search>` given by name with
  `resolve_case_quietly`, `case_id_quietly` or `resolve_search_quietly`
  and never writes the `notice:` of a match by name: its plan's
  preflight says it (`active_case_line`, `matched_line`, and
  `action::Checked::scope_lines` from `case_by_name` and
  `search_by_name`). The match itself never reaches stderr; waits and
  retries may still write progress lines there. A plan about a search
  gives each named source as an object of its preflight, the address or URL under
  `namedSource` (`commands::named_source_line`), and never in a plain
  line or an effect: a saved search's list is tenant text.
- `src/commands/` holds the bodies of the read commands: `case.rs`,
  `search.rs` and `operation.rs`, with key resolution in `mod.rs`.
  `case.rs` also holds `CaseClose`, the `WriteCommand` of `case close`:
  the case must be active and carry `naming.marker` (or have been created
  by the signed-in account) unless `--any-case`; its `custodians`,
  `noncustodialDataSources` and `legalHolds` are each read to the last
  page through paging links to that list alone, any entry refusing with
  `CaseHasHolds` (whose message names `hold release` for each legal hold
  id `HoldId::parse` accepts, at most `RELEASE_COMMANDS_SHOWN`, under
  `RELEASE_ADVICE`) and a failed read with `ClosePrecheckFailed` (a broken
  sign-in keeps `TokenUnavailable`), and read again, ownership included,
  after approval (`recheck`). The
  POST has no body (`WriteRoute::takes_body`), the plan asks for the case
  name typed (`WritePlan::with_typed_confirmation`), `--wait` polls the
  case through `Poller` until `closed`, and an unclear outcome reads the
  case once. `case.rs` also holds `CaseCreate` and `search.rs` `SearchCreate`, the
  `WriteCommand`s of `case create` and `search create`: each lists the
  cases or the case's searches to the last page and refuses a name in use
  (`CaseNameInUse` in any status, `SearchNameInUse`), lists the same again
  to name candidates after an unclear outcome, and warns when Graph's
  answer differs from what was observed (201, `status: active`, the echoed
  `contentQuery` and `dataSourceScopes`). `search create` runs
  `kql::enforce` in `check`, and refuses a case that is not active
  (`CaseNotActive`). A `--description` or rendered description always
  ends up holding `naming.marker`. With named sources, `search create` checks
  each address and `--site` before sign-in (`checked_persons`,
  `checked_sites`), looks each person up through `commands/directory.rs`
  (`find_person`: `GET /users?$filter=mail eq …`, then `GET
  /users/{address}`, each with the user's names for the own-name plan
  warning (`own_name_warnings`, which names positions only), and with `--with-onedrive`
  the user's `mySite`; every
  refusal is `SourceRefused` naming the flag's position, never the value),
  looks up each validated `--team` by group id or mail with `find_team`
  (`GroupMember.Read.All`, Docs), then
  writes the intended list (`src/sources.rs`, `IntendedList::render`) into
  the description, runs the guard with `Override::Named`, and plans the
  series with `WritePlan::with_sources`; `recheck` looks every source up
  again and refuses with `SearchChanged` when the list differs or a
  lookup fails (a broken sign-in kept); `applied` reads the search's
  additional sources back and returns `sourceOutcomes`, exiting 4 for any
  source not present. `search.rs` also holds `SourceAdd`, the
  `WriteCommand` of `search source add`: one listed source that a complete
  read shows missing, refused with `SourcesUnverified` in the plan and the
  recheck while an additional source that could be it cannot be read
  (`sources::unreadable_for`, which counts any entry of no known type),
  and, for a listed OneDrive or a listed site with a `/personal/` path,
  by `holds::onedrive_holder` (the hold source check's
  `covers_onedrive`, `may_cover_onedrive` and `may_hold_onedrive`):
  `SourceRefused` when a user source covers it, `SourcesUnverified`
  when one may hold it. `applied` and `reconcile` give `unread`, never
  `absent`, by the same checks (`read_back`).
  Two mailbox or team entries with one address are a repeat in a
  search's list as in a hold's (`Intended::same_mail`). A
  `<case>` or `<search>` that is an id is used as given, with no read; a
  name is matched exactly against the whole list, which must reach its
  last page. A command returns `Produced { exit_code, document }`, and
  `cli` prints the document. `commands/kql.rs` is `purview kql`, which is
  local: `cli` builds the query and reads `guard` from `config.json`, with
  no sign-in.
- `src/commands/hold.rs` is `hold list` and `hold get`, read-only
  (`docs/SPEC.md` section 3.5, phase 8). `hold list` reads
  `ReadRoute::LegalHolds` through `list_partial`; a list that stops early
  is exit 4 with `ListIncomplete` (the envelope whole, as `case record`
  prints it), a first page that fails the command's error. The list
  answer gives every hold `status: null` and an empty `contentQuery`
  (Observed, `docs/api-notes.md`), so `read_each` then reads each listed
  hold by its id (`read_by_id`, one at a time, the answered id pinned) and
  `STATUS`, `ENABLED` and `QUERY` come only from that read (`Listed`); JSON
  gives the record read. A hold not read (a failed read, an answer that is
  not an object or carries another id, or an id `HoldId::parse` refuses)
  shows `?`, `?` and `(unread)`, never `(all content)`, keeps the list
  entry in JSON without `status`, `contentQuery` and `isEnabled` and with
  `readError` (`case::failure_parts`, or `HoldNotRead` and 0), and is a
  stderr warning by code and status and a `HoldNotRead` reason, exit 4,
  naming the hold by id only when `HoldId::is_hyphenated_guid` holds, else
  by position (`unread_reason`); a broken sign-in on a read by id is the command's error, before
  anything reaches stderr. `MARKED` shows
  whether the description holds `naming.marker`, which `cli` reads from
  `config.json` before sign-in, for information only. `resolve_hold`
  finds a `HoldKey` (`model/valid.rs`: `--hold-id`, an id only, or
  `<hold>`, one policy's id or exact name) in the case's hold list read to
  its last page: a later page that fails or a list that stops early, an
  entry that is not an object or has no non-empty string `id`, the
  matched entry's id when `HoldId::parse` refuses it, or (for `<hold>`) a
  `displayName` that is missing or neither a string nor `null` is
  `HoldPrecheckFailed`; a first page that fails is Graph's error, as in
  the case and search lookups; no match `HoldNotFound`; several
  `AmbiguousHold` (ids and dates, never a name: the list answer leaves
  `status` `null`, Observed). The policy is read
  by id (`ReadRoute::LegalHold`) and an answer with another id refuses;
  the notices of a case (`case_id_quietly`) or hold matched by name are
  written only after that read and the source reads. Every hold read
  drops Graph's message (`commands::without_graph_message`, shared with
  `case record`), and a source-list warning gives the code and status
  only (`case::failure_text`). `hold get` then reads both source lists as
  `search get` does, leaving out a list that stops early, and adds
  `scope`/`scopeReason`, `sourceCheck` and `effective`/`effectiveReasons`
  from `src/holds.rs`. `QUERY` and the human `Query` read `(unreadable)`
  for a `contentQuery` that is neither a string nor `null`.
- `src/commands/hold_write.rs` is `hold create` and `hold source add`
  (`docs/SPEC.md` sections 3.5 and 6.10, PR 8.2). Sources: `--person`
  (`PersonReads::hold`, with `--with-onedrive` the user's `mySite`),
  `--team` (`find_team`; the group mailbox only, and only with a `--site`,
  never looked up) and `--site` (`checked_hold_sites`: `checked_sites`,
  then `site_root`, an empty path or `/sites/<name>` or `/teams/<name>`,
  refused as `SourceRefused` naming `--site #N`). Each
  listed source is one request (`hold_source`): mailboxes `AddHoldUserSource`,
  OneDrives and sites `AddHoldSiteSource` in the form
  `model::requests::HOLD_SITE_FORM` (the object `{"site": {"webUrl"}}`,
  Docs; Not checked until PR 8.0b). With a site or OneDrive, the
  mail-only flags (`MAIL_ONLY_FLAGS`) and `date>=`/`date<=`
  (`kql::parser::date_restrictions`, `date_refusal`) are `HoldQueryRefused`
  before sign-in, and in `hold source add`'s `hold_now`; the plan carries
  `TEAM_WARNING`, `TEAM_UNCHECKED`, `SITE_UNCHECKED` and
  `FILES_QUERY_WARNING` as `Kinds::of` says. Effects name sources by kind
  and id only (`source_text`).
  `HoldCreate`: `check` refuses the hold templates' search-only variables
  (`Naming::check_hold_templates`), a list marker in `--description`,
  `--requester`, `naming.hold_description` or `naming.marker`, and
  `itemclass:` and `NEAR(n=N)` (`HoldQueryRefused`), and parses the query with
  `Override::Named` (no generic-query refusal); `plan` needs an active
  case, renders the name and description (with `{case_short}`) and checks
  the rendered description for list markers before any hold-list or
  directory read, lists the case's holds to the last page (`HoldNameInUse`
  with status 0 on a match, `HoldPrecheckFailed` for an unreadable name),
  looks each `--person` up (`PersonReads::hold`, the holds' not-found
  sentence), writes `HoldList` (with the query's digest) into the
  description and plans `WritePlan::create_hold` with the case name typed;
  `recheck` reads the case, its hold names (`name_free`, shared with
  `plan`) and each `--person` and `--team` again (`HoldNameInUse` for a name taken since,
  else `HoldChanged`; a broken sign-in kept); `cli`'s `HoldQueryArgs::built`
  runs `checked_query_flags` with `KqlText::Strict` and `built_query`;
  `refusal` turns a 409 `Conflict` into `HoldNameInUse` with status 409 and
  a fixed message; `applied` reads the hold and both source lists once
  (`read_back`) and gives `sourceOutcomes`, `effective`, `resume` and the
  exit-4 reasons `SourcesIncomplete`, `QueryChanged`, `HoldNotRead`,
  `HoldScopeUnverified`, `HoldNotApplied` (`holds::placement_problems`) and
  `SourcesUnverified` (the description read back does not hold the list
  written, `holds_list`); `hold source add` is advised only when
  `add_advisable` holds and a listed mailbox reads absent, and every release
  or removal advice, in a plan or a reason, is `RELEASE_ADVICE`;
  `reconcile` lists holds with the planned name. `HoldSourceAdd`
  (`--hold-id` and one `AddedSource`: `--person` with or without
  `--onedrive`, `--team` or `--site`, found in the list by `listed_index`,
  by kind and directory id, a site by URL, and compared by
  `same_as_listed`): the hold must hold one hold list
  (`SourcesUnverified`), be enabled with the query its list records
  (`HoldNotAddable`) and have an established scope (`HoldScopeUnverified`);
  the source must be listed with the same id and address or URL, and absent;
  `recheck` reads the case (still active), then compares `holds::subject`,
  the source's state and the directory (`HoldChanged`); `applied` reads the hold again and fails closed as
  `hold create` does, `SourcesUnverified` included.
- `src/commands/hold_release.rs` is `hold release` (`docs/SPEC.md`
  sections 3.5 and 6.10, PR 8.3), `HoldRelease`: `plan` needs an active
  case (`release_case`: a failed case read is `HoldPrecheckFailed`, at the
  recheck too), refuses a policy whose `isEnabled` is not a boolean or whose
  `displayName` is missing or neither a string nor `null` (`readable_policy`), finds the hold by `--hold-id` with
  `hold::resolve_hold_listed` (which also returns the case's hold list),
  reads both source lists to their last pages (`HoldPrecheckFailed` by
  code and status for any failure, a broken sign-in kept) and
  `holds::subject` (`HoldScopeUnverified`); any hold, marked or not, is
  released. The preflight holds the hold's state under
  `output::UNTRUSTED_KEYS` (`hold_state`, with `query`: `matches`,
  `changed`, `unreadable` or `unrecorded`, and `scopeEqualsList`) and the
  other holds (`others_line`, count and ids, no status, since the list
  answer leaves it `null`); `release_warnings` always gives
  `RELEASE_ADVICE` when another hold exists. The plan is
  `WritePlan::release_hold` with the hold name typed. `recheck` reads the
  case and the hold again and compares the subject and the query check
  (`HoldChanged`); `refusal` drops Graph's message, as `cli`'s
  `without_release_text` does for an unclear outcome; the runner treats a
  release answered with a success other than 204 as an unclear outcome
  too. The first hold-list failure gives fixed text, never the `--hold-id`
  given. `applied` gives
  `deleteAccepted`, `policyGone`, `holdId` and `sources`; `--wait` runs
  `Poller::until_gone` (exit 5 or 130 in the release's own shape, a 403
  or other read failure exit 1), then `close_notice` names `case close`
  after three complete empty reads. `reconcile` reads the hold once.
- `src/commands/review_set.rs` is `review-set list` and `review-set get`,
  read-only (`docs/SPEC.md` section 3.5, phase 10, PR 10.1), modelled on
  `hold.rs`. `review-set list` reads `ReadRoute::ReviewSets` through
  `list_partial`; a list that stops early is exit 4 with `ListIncomplete`,
  a first page that fails the command's error. Columns `ID`, `NAME`,
  `CREATED`, `MARKED` (`naming.marker` in the description, read before
  sign-in, for information only). `resolve_review_set` finds a
  `ReviewSetKey` (`model/valid.rs`: `--review-set-id`, an id only, or
  `<review-set>`, one set's id or exact name) in the case's review-set list
  read to its last page: a later page that fails or a list that stops
  early, an entry with no non-empty string `id`, a matched id that
  `ReviewSetId::parse` refuses, or (for `<review-set>`) an unreadable
  `displayName` is `ReviewSetPrecheckFailed`; no match `ReviewSetNotFound`;
  several `AmbiguousReviewSet` (ids and dates, never a name). The set is
  read by id (`ReadRoute::ReviewSet`) and an answer with another id
  refuses. `review-set get` then reads `ReadRoute::ReviewSetQueries` to its
  last page and puts it on the record as `queries`, or warns (code and
  status only) and removes the key. Every read drops Graph's message
  (`without_graph_message`); a first page of the review-set list that
  answers 400 naming a content search case (Observed, `docs/api-notes.md`)
  keeps Graph's code and status with the fixed `NO_REVIEW_SETS` message
  (`list_error`). The case and name-match notices are
  written only after the last read. No `operations` key: an add's
  relationships could not be read in PR 10.0 (`docs/SPEC.md` section 3.5).
- `src/commands/review_set_write.rs` is `review-set create` and
  `review-set add` (`docs/SPEC.md` section 3.5, PR 10.2).
  `ReviewSetCreate`: `cli` checks `--name` (at most `NAME_MAX`, 64
  characters, Docs) and `--description` with `sent_text` before sign-in;
  `plan` needs an active case (`hold_write::active_case`), lists the case's
  review sets to the last page (`name_free`: `ReviewSetNameInUse` with ids
  and dates, `ReviewSetPrecheckFailed` for a gap or an unreadable name),
  adds `naming.marker` and plans `WritePlan::create_review_set`, marked
  `with_own_text`, approved with `y` or `--yes`; `recheck` reads the case
  and the names again; `applied` takes the id from the body, never
  `Location`; `reconcile` lists review sets with the planned name. `cli`'s
  `run_write` drops Graph's message from its errors
  (`without_graph_text` with `Withheld::ReviewSet`, and
  `Withheld::ReviewSetAdd` for an add). `ReviewSetAdd`
  (`--review-set-id` only): the case active, the review set read by id
  (`resolve_review_set`), the search through `action::check_search`, the
  duplicate check over `ADD_ACTIONS` (`--allow-concurrent`,
  `--after-running`), and `report::latest_estimate` with `size_check`
  (under `--include-partially-indexed` the size adds
  `unindexedItemsSize`, else `VolumeUnchecked`); the plan
  (`WritePlan::add_to_review_set`) puts the review set, the search and
  each named source in objects under untrusted keys and asks for the
  review set's name typed (`typed_name`, the id when the name is blank);
  a `displayName` that is missing or not a string or `null` is
  `ReviewSetPrecheckFailed` (`readable_name`); after an `--after-running`
  wait the case and the review set are read again; the plan carries
  `action::copilot_warning_review_set` and `action::channel_warning`;
  `recheck` reads the case, the review set (`ReviewSetChanged`), the
  search (its name pinned too, `SearchChanged`), the estimate (a size
  block before `SearchChanged`) and the duplicates again, then sets the window's start five minutes before
  its end; `applied` runs `ActionRun` with `evidence_of: None` and
  `AddCheck`, whose `verify` is the weaker operation check (action and
  add detail, `createdBy.user.id` the account's oid, `createdDateTime`
  in the window, the options as sets through `wire::option_set`, where
  `0` is the empty set as Graph echoes it (Observed, PR 10.2), and any
  `reviewSet` or `search` Graph gives), anything else
  `UnexpectedLocation`; the result has `verified`, `relationships`
  (`unread` when either cannot be compared), `sent`,
  `collection: "unchecked"` and `files` (each downloaded file's path under
  `localPath`, an untrusted key, and `declaredSize`, Graph's `size`, which
  is not the file's length, and each file not downloaded by name and
  `declaredSize` only, with `DECLARED_SIZE_NOTE` in `notes`), and a stopped run adds `verified`, `sent`
  and `earliestCreatedDateTime` (`AddCheck::stopped`). `reconcile` lists
  adds since the window's start through `action::started_since`, reads up
  to ten for their options, and notes they cannot be told apart by
  review set or search. `operation get` on an add adds `reviewSetId`,
  `searchId` and `relationships` (`shown_relationships`), and `--check`
  downloads its files without reading them, naming each on stderr by
  the position `fetch` gave it (`Done::position`, `Fetched::unverified`
  for a file left unverified, listed in its place), never by name; its human view shows `createdBy.user.id`.
  `download` on an add, or on a review set's export
  (`OperationDetail::ReviewSetExport`, of which `evidence_files` takes only
  the `Reports-` files, never read, and whose action must be
  `contentExport`, else `FileNotDownloadable`), puts each path under `localPath` in JSON. Every
  fetch of an add's files (`commands::download::fetch`, `size_is_length`
  false only for the add action with add detail) builds each
  `DownloadableFile` with `size` `None`, `length_from_server` true and
  Graph's figure, when not 0, in `declared_size`, since an add's `size`
  is not its file's length (Observed, PR 10.2): `DownloadClient::fetch`
  caps it at Content-Length (else `max_unknown_size`), within
  `max_size`, checks the body against Content-Length and the zip check,
  and `download`'s JSON adds `declaredSize` and the note; every other
  action's files are still compared with Graph's `size`. An operation
  whose action and type disagree about being an add, or an add whose
  type is missing or unknown, is refused with `FileNotDownloadable`
  (`MIXED_ADD`) before planning. After an
  `--after-running` wait, the rest of the plan and the check after
  approval (`WriteCommand::recheck_or_stop`) listen for Ctrl-C, since
  tokio's handler stays installed, and stop with exit 130, nothing sent.
- `src/commands/review_set_export.rs` is `review-set export`
  (`docs/SPEC.md` section 3.5, PR 10.3), `ReviewSetExport`
  (`--review-set-id` only). `cli` checks `--name` and `--description` with
  `sent_text` before sign-in; `plan` checks the description with
  `naming.marker` added, needs the account's object id and an active case,
  reads the review set by id (`resolve_review_set`, `readable_name`), and
  reads the case's operations once (`busy`, over `action::active_unless`):
  an
  unfinished add blocks with `safety::Blocked::Filling`
  (`ReviewSetFilling`) unless Graph names another review set for it, and
  `--allow-concurrent` does not override it; another unfinished
  `contentExport` blocks with `Blocked::Concurrent` unless
  `--allow-concurrent`; an entry whose action cannot be read, or is none
  of `OTHER_ACTIONS` (the other actions Graph documents), counts as
  both (`action::active_unless`), and an add is finished only by
  `OperationStatus::is_known_finished`, the rule `active_among` shares.
  An id Graph gives for a review set is compared by
  `review_set_write::compare_id`, shared with `review-set add`: `Same`
  (`routes::same_opaque_text`), `Maybe` (the same GUID in another form,
  such as 32 bare digits) or `Different`. Each use fails closed on
  `Maybe`: an unfinished add blocks, and the operation check verifies
  with `relationships` `unread`. Both commands' `verify` return
  `NotVerified::Differs` or `Missing`; for an operation that ended
  `failed` or `submissionFailed`, `Missing` alone makes `after_send`
  return the failed operation with `Finished::unverified`
  (`failed_unverified`, also appended to the exit-4 reason; `verified:
  false`, nothing downloaded), and `Differs` is always
  `UnexpectedLocation`, as is an operation whose id was in the operation
  list read at the recheck (`ActionRun::existed`, which `review-set add`
  fills too, from its plan's list under `--allow-concurrent`).
  Graph's message is dropped from the operation-list read and from a read
  that ends the wait. `--after-running` waits for every entry the plan
  would block on (`action::wait_for_active_unless` with the same rule), and
  a refusal advises the flag only when every entry that blocks, which
  are the ones the wait examines (`does_not_block`), is
  `Active::waitable` (`Busy::waitable`, `wait_advice`); the `--allow-concurrent` warning is
  given only when no add blocks. It then reads the case and the review set
  again under Ctrl-C. The plan (`WritePlan::export_review_set`, the body
  `model::requests::ExportReviewSet`: `outputName`, `description`,
  `exportOptions` always `originalFiles`, `exportStructure` from
  `--format`) puts the review set's name and each other export's
  `outputName` in objects under untrusted keys, lists the finished adds
  (at most `FINISHED_SHOWN`) since Graph gives no count of a review set's
  items, is never marked `with_own_text`, and is approved with `y` or
  `--yes`. `recheck` reads the case, the review set (`ReviewSetChanged`)
  and the operations again, then sets the window's start five minutes
  before its end. `applied` runs `ActionRun` with `set_export`
  (`ExportCheck`), whose `verify` checks the action and export detail, the
  `outputName` sent, `createdBy.user.id`, `createdDateTime` in the window
  and the `reviewSet` when Graph gives one (`relationships` `read`, else
  `unread`), anything else `UnexpectedLocation`; the download keeps
  `download::Keep::Reports`, each file's path under `localPath`, and a
  content part the export lists is `notDownloaded` with the exit-4 reason
  `ItemsNotDownloaded` and the `download` command (not under
  `--no-download`). The result has `verified`, `relationships`, `sent` and
  `collection: "unchecked"`; a stopped run (`ExportCheck::stopped`) adds
  `verified`, `sent` and `earliestCreatedDateTime`, wraps the `outputName`
  itself under `--wrap-untrusted`, and names the flag, never the name, on
  stderr. `reconcile` lists exports since the window's start
  (`action::started_since`), reads up to ten and marks each by whether its
  output name, and its review set when given, are the ones sent, never
  showing the name. `cli` drops Graph's message (`Withheld::ReviewSetExport`).
  `operation get` on a review set's export adds `reviewSetId`,
  `relationships` and `collection`, and `--check` downloads its `Reports-`
  files without reading them.
- `src/holds.rs` is a hold's intended list and state: `HoldList` and
  `find` (`[[purview-hold-sources v1: …]]`, the entry format of
  `sources::Intended`, sites alone allowed but each a site's root
  (`SiteUrl::is_site_root`), an optional first `query
  sha256:<hex>` entry, and `render`), `query_state` (`sourceCheck.query`),
  `placement_problems` (the exit-4 reasons of a hold's result), `subject`
  (what `hold source add` compares after approval), `scope` (each source's kind from its collection;
  `@odata.type` optional but never another type; a user source's `email`
  under `sources::usable_address`, `includedSources` as a set of
  `mailbox` and `site`, and `siteWebUrl`, a OneDrive URL, when it includes
  `site`; a site source's `site.webUrl` in `SiteUrl` form and a site's root
  or a OneDrive, `SiteUrl::is_site_root`, the rule placement uses), `not_effective`
  (fixed reasons, failing closed; `holdStatus` matched exactly) and
  `source_check` (`present`, `conflicting`, including a listed OneDrive
  that a user source's `siteWebUrl` covers, `absent` only when both lists
  were read, `unread` (also when an entry of the list does not give its
  address or URL in the allowed form, or, for a listed OneDrive, a user
  source could hold it without a OneDrive URL, `may_hold_onedrive`), and
  the sources the list does not hold). Reasons name sources by kind and position only.
- `src/commands/record.rs` is `case record`, read-only: the case
  (`resolve_case`), its searches and each one's three source lists, the
  operations (`operation::resolve`, as `operation list --resolve`), and the
  hold lists (`case::hold_reads`), every list read through
  `GraphClient::list_partial`, which refuses a paging link to another
  path and keeps the pages before it. A list that
  stops before its last page, or fails, is a reason under
  `outcome` (`ListIncomplete`; an operation that cannot be read is
  `OperationNotRead`), exit 4, the pages read kept, each reason also a
  stderr warning; a broken sign-in stays the command's error. A search is
  `tenantWide` only with a description that is a string or `null` and holds
  no intended list, the scope `allTenantMailboxes` and every source list
  read and empty (`every_mailbox`), else `unlisted`; `teamsCoverage` comes
  from `action::channel_warning` only for a search verified as the action
  preflight verifies it (`sources_equal`), else it is unknown. A failed
  case read loses Graph's message (`without_graph_message`). An operation is put under a search
  only through its report in the data directory (`parse::downloaded`, then
  `ReportFiles::read` for the Summary): the Summary must give a `Job ID`
  equal to the operation's id, the report must hold one Summary file
  that gives no matching key twice with different values
  (`SummaryFile::conflicts`),
  exactly one search must have its `Search Name` and `Query`
  (`match_search`), no search may have an unreadable name (or, of that
  name, query), and the search list must be complete;
  every other operation is listed with an `Unmatched` reason, and one with
  no usable download with the `operation get --check` command (`--wait
  --check` while it runs). `holds.none` is false when any entry was seen,
  else null when a hold list is incomplete. Nothing is
  downloaded. Tenant text in the JSON sits under keys of
  `output::UNTRUSTED_KEYS` (`summary`, `location` (a failed location's name
  and subtype), `failureMessage`, and `namedSource` for the addresses and
  URLs of the intended list and of the additional sources), the
  `notes` are fixed text, and `--markdown` escapes tenant text (`md`,
  `md_code`).
- `src/commands/action.rs` is the action preflight of `docs/SPEC.md`
  sections 6.4 and 6.7: `check_search` (the search by id or unique name,
  `dataSourceScopes` exactly `allTenantMailboxes` or `ScopeUnverified` /
  `ScopeNotAllowed`, the custodian and non-custodial lists empty to their
  last page or `SearchHasSources` / `ScopeUnverified`, the additional
  sources either empty with no intended list (tenant-wide) or equal to the
  intended list in the description (`named_sources`, through
  `sources::find` and `sources::differences`; `Checked::sources`), else
  `SearchHasSources` or `SourcesUnverified`, and the guard on its current
  query, with `Override::Named` on a named search; `recheck` compares the
  sources too), `location_warnings` (an estimate's Locations against the
  intended list, warnings only), `active_operations` (operations of an action not yet finished,
  which may be duplicates: `$expand=search` is refused, Observed) and
  `started_since` (reconciliation by `createdBy` and creation time), each
  over a list of actions (`EXPORT_ACTIONS` for reports and exports), and
  `ActionRun::after_send`, the run after an action's one POST: the 202
  and its `Location` header (`GraphClient::operation_in_location`, key or
  path form, `UnexpectedLocation` otherwise), the wait (`Poller` with a
  30-second not-found grace), the check that the operation is of the
  action sent, the download through `commands::download::fetch` and the
  collection check, with `Finished::finish` for `--strict`. An export
  downloads its `Reports-` parts first (`download::Keep::Reports`), counts
  their rows and their unique items (`ExportCount`: one `report::items::Dedup`
  over every part, Copilot rows left out; a failed unique count, such as
  `TooManyUnique`, is `null` with a reason and never stops the row count),
  and downloads every part (`download::Keep::Every`) only when its
  `ItemsGate` allows, which compares rows alone, else exits 4
  with `ItemsNotDownloaded`; an estimate or item report never downloads an
  items part (`Keep::NoItems`). `evidence_files` is the
  one rule for which files may be evidence, shared with `operation get
  --check`: action and detail must agree, an export's are its `Reports-`
  files, and no `Items.*.zip` or `PSTs.*.zip` part (`is_content_part`)
  ever is. A stopped
  action resumes with `operation get --wait --check`, or `--check` alone
  after Ctrl-C during the download, never `download`. `zipread::zip_end`
  reads a zip as ending at its end record, allowing up to
  `MAX_TRAILING_BYTES` after it (Observed on an items part), through
  `zipread::Bounded`.
  `commands/estimate.rs` is `estimate`: a plan that a duplicate blocks
  without `--allow-concurrent` (`safety::Blocked::Concurrent`,
  `ConcurrentOperation`), or that `--after-running` waits out before the
  plan (`action::wait_for_active`, through `Preflight`'s `interrupt`; the
  deadline and Ctrl-C are `Planned::Stopped`, exit 5 or 130, nothing sent), then `after_send` and the volume warning (`report::volume`, the `volume`
  limits of `config.json`, read only as far as a command's `volume_use()`
  is true); `--strict` adds `FailedLocations` or `EvidenceMissing`, never
  a volume reason. `commands/report.rs` is `report`: the same preflight
  over item reports and exports, then the size limit against the search's
  latest estimate (`ReadRoute::LastEstimate`, `latest_estimate`,
  `size_check`), scaled first by `SizeFactor` (`volume.size_factor_teams_context`
  with Teams context on and a query that `action::excludes_teams` does not
  exclude, else 1; the plan and the recheck use the same),
  which blocks the plan with `TooLarge` or
  `VolumeUnchecked` unless `--allow-large`; the Teams context choice,
  exactly one of `--teams-context` and `--no-teams-context`, checked in
  `cli` before sign-in (`defaults.teams_context` is ignored), and the
  plan line when `action::excludes_teams` holds; the
  `ExportReportRequest` body; `after_send` with `EvidenceOf::Report`; and
  reconciliation that reads each candidate for its true action; and
  `--profile`, which reads `identity` and `defaults.top` before sign-in
  (`WriteCommand::profiles`, `safety::ProfileSettings`) and profiles the
  zip read as evidence (`Finished::evidence_path`), or exits 4 with
  `ProfileUnavailable`. The same
  file is `export create` (`Collect::Export`): the `ExportResultRequest`
  body (`exportFormat` from `--format`, `model::requests::ExportFormat`,
  `msg` by default and then byte for byte as before), the plan's export
  warnings, and every part downloaded, with only the `Reports-` part read.
  `ActionRun::existed` holds the operations last listed before the request
  (`list_operations`) and `ActionRun::export_format` the format sent: an
  operation that existed, or of another `exportFormat`, is
  `UnexpectedLocation`, nothing downloaded.
  With `--format pst` the plan adds `PST_WARNING` and the line
  `export format: pst`; `export_size` puts
  `size` in the result (the estimate's size, the factor, and once every
  items part is downloaded their total and its ratio to the estimate).
  `--include-partially-indexed` (`ReportFlags::partially_indexed`, a
  `model::requests::PartiallyIndexed`, with `--advanced-indexing`, which
  Clap's `requires` refuses alone) sends `ExportOptions`' criteria
  `searchHits,partiallyIndexed` and, with advanced indexing, appends
  `advancedIndexing` to `additionalOptions`; without them the body is byte
  for byte as before. `unindexed()` makes `latest_estimate` add
  `unindexedItemsSize` in `plan` and `recheck`, as `review-set add` does,
  and mark a 0 `uncounted` (the size a lower bound, refused as
  `VolumeUnchecked` or `TooLarge`; the item count kept) unless the
  estimate's `statisticsOptions` holds `includeUnindexedStats`, which the
  tool's `estimate` does not send;
  the plan adds a preflight line with the criteria, options and location,
  `PARTIALLY_INDEXED_WARNING` (`PARTIALLY_INDEXED_ADVANCED_WARNING` with
  advanced indexing) and, when the default item limit applies,
  `LOW_DEFAULT_WARNING`; and `ActionRun::export_echo`
  (`action::ExportEcho::check`, run only on an operation that succeeded
  in full or in part) makes `after_send` refuse with
  `UnexpectedLocation`, before any download, an operation whose
  `exportCriteria` or `exportLocation` is not the set sent
  (`Echo::Refused`; `wire::option_set` keeps every member of a list, `none`
  and `0` included; only a whole value `none`, `0` or empty is the empty
  set). Its `additionalOptions` is `Verified` as sent, or with its one
  value Graph hides without `Prefer: include-unknown-enum-members`
  (`includeReport`) read back as `unknownFutureValue` or left out (Derived
  from the Docs and the fixture `operation-exportresult-succeeded.json`);
  `Unverified` when that sentinel replaces, or all are left out of, two
  or more such values (as with `--advanced-indexing`, which
  `ADVANCED_INDEXING_WARNING` warns of, or `--friendly-names`); else
  `OptionsMismatch`. The last two, and an echo not checked because the
  export did not succeed (`OPTIONS_NOT_CHECKED`), set the gate to
  `ItemsGate::report_only_because` (report part only, other parts give
  `ItemsNotDownloaded`; under `--no-download`, the last two still give it
  when the export lists parts beyond the report), and the result's
  `optionsEcho` says which.
  `ExportEcho::sent` goes into the `--no-wait` result and, through
  `ActionRun::stopped_after`, the stopped documents; `operation get` adds
  `optionsEcho` (`read` or `unverified`, `action::recorded_echo`) to an
  export whose criteria include `partiallyIndexed`.
  `model::requests::ExportExtras` holds the six options of PR 9.15, whose
  values `ExportOptions::additional` appends. With any of them the export
  is held to its echo, and the plan adds `EXTRAS_WARNING`
  and, with `--cloud-attachments`, `CLOUD_ATTACHMENTS_WARNING`. With any of them and
  `--format pst`, not yet observed together, the export is report-only
  (`Report::report_only`): `ItemsGate::report_only_because` refuses every
  part beyond the report before any limit (`ItemsNotDownloaded`),
  `volume_use()` is `VolumeUse::ExportSize`, and `cli` refuses `--max-items`
  and `--max-size` before sign-in.
  `commands/parse.rs` is `parse locations|failures|coverage|
  summary|items|profile`, local (`coverage` reads several estimates of one
  query through `report::estimate::coverage`, where only a row with the status `Succeeded`, in a run whose collection
  could be checked and that records no failure for it, shows a location
  searched in full); each takes a zip or folder path, or a
  case id and an operation id (`downloaded`: the operation's report in
  the data directory, found through `manifest.json` by the evidence rule,
  else `ReportNotDownloaded`; `cli`'s `report_path`); `parse items` writes JSON Lines through
  `output::write_json_line`, which `export read` shares, and `parse
  profile` prints one document or a `SECTION`, `NAME`, `COUNT` table.
  `cli`'s `ItemFilterArgs` holds the filter flags both share. `operation get --check` downloads the evidence file and
  sets `collection`, and for an estimate `settings`
  (`summary::estimate_settings`, as `estimate` shows it).
- `src/msg/` reads `.msg` items from memory, with no I/O: `cfbread.rs` is
  the Compound File Binary container through `cfb` in its strict mode, `props.rs` the MAPI
  properties of MS-OXMSG (`__substg1.0_<id><type>` streams and the fixed
  `__properties_version1.0`, whose header is 32 bytes for the message,
  24 for an attached message and 8 for a recipient or attachment), and `body.rs` the body selection of
  `docs/SPEC.md` section 4.11 (`PidTagHtml` decoded with
  `PidTagInternetCodepage`, cleaned and converted with `html2text`, then
  `PidTagBody`, then `PidTagRtfCompressed` through `rtf.rs`, which
  decompresses it and gives the HTML it was made from or its text, read only
  when neither of the others holds text, then `rtfOnly`, `attachmentOnly`, `emptyBody` or
  `noBody`); `export read`'s summary lists each item with an error
  (`Unread`, at most `UNREAD_SHOWN` by name). `msg::parse_msg` is the entry point.
  `src/export/join.rs` is the export join of `docs/SPEC.md` section 4.8
  (`normalise_target_path`, `is_item_entry`, `Join`), and
  `src/export/index.rs` is `export index`: local, each items zip opened
  under `ZipLimits::export` (`limits.export_zip_entries`) and listed from
  its central directory, no entry decompressed but HTML files, each part named by the
  server name `manifest.json` gives it, and the report (a zip, or one
  items CSV through `items::read_csv`) read whole through `items::read`
  before any record is written; a `.pst` file (`join::is_pst_file`, any
  outside `SharePoint/`) is listed through `src/export/pst.rs`: `with_pst`
  opens it in place and gives a `Scan`, the reader's `Listing` with each
  item's Internet message ID when there is a report, `Scan::joined` an
  item's rows (one message's rows, agreed by `ItemRow::merged`) and
  `Scan::left` the rows no item joins, which `Join::put_back` counts
  (`Join::new` is given the `.pst` files the zips hold, so that a row's path
  is split only at one of them);
  what could not be read is a `Faults`, whose reason is `PstUnreadable`;
  exit 4 when an entry is not understood, a
  row's item was not exported, an entry or row is unjoined or a part is
  missing. `Join::left` gives each row that no entry took one state
  (`Left`), by the `Verdict` the command gives of it; `export read` uses
  it with the filters (`Filters::may_match`) and the selection.
  `src/export/transcript.rs` reads a Teams transcript (an HTML file outside
  `SharePoint/`): `Page` finds the tags in one pass, `Page::message` takes
  the parts it knows out of a message's container, and the rest is the body;
  `Transcript::stray` is text, a picture or an unread card it does not give.
  `export read` makes each message an item (`Content::Chat`), and `export
  index` lists the file once.
  `src/export/join.rs`'s `is_document_entry` is the one test of a
  document entry (any file below `SharePoint/`), and `is_item_entry` of an
  item (any other `.msg`), so entries with friendly names are read, and
  `kind` gives each record's `kind` (`NOT_UNDERSTOOD` for any other entry
  but an empty folder, `is_folder_entry`); `export index`, `export
  read`, `export document`, `refuse_report_files` (which does not judge a
  document's entry, so a user's `.zip` passes) and `refuse_pst_part`
  (whose `.msg` and `.pst` name tests skip documents) all use it.
  `document_file_name` keeps the narrow rule for `export document`'s file
  name: the entry's 32 hex digits, or `document-` and 32 of its SHA-256
  for a friendly name, then a dot and 1 to 16 ASCII letters and digits
  that `untrusted_file::acts_when_shown_in_folder` does not name, else
  nothing; `document_extension` is the entry's last extension after
  `untrusted_file::last_extension` trims trailing dots and white space. A document's
  record, in `export index` and `export read`, adds `document`
  (`export::index::document_fields`, from `report::items::DocumentFields`
  on `ItemRow`, whose columns are never reported missing); a mail item's
  record never has it. `export read` reads no bytes of a document or of an
  entry not understood, sends its record from the reader thread under a
  permit (`listed_record`), then one for each row not exported
  (`not_exported_record`), and writes them through `write_listed`: marked
  `unchecked` under `--match`, never seen by `Threads`, counted by kind.
  `src/export/document.rs` is `export document`: local, an `--entry` that
  `is_document_entry` refuses is refused before the zip is opened, then
  the zip is opened through `export::index::Parts`, and `refuse_pst_part`
  runs when it does not hold the entry; the entry, matched exactly and read under
  `--max-entry-bytes`, is written whatever its kind with
  `attachment::write_new` into `attachment::checked_out`'s `--out`, named
  by `join::document_file_name` (`extensionKept`), never the row's file
  name, then marked by `export::untrusted_file::mark_origin`; an entry
  whose last extension is a folder kind gets `FOLDER_KIND_WARNING` in
  place of the narrow rule's warning, and the
  result gives `sha256`, `originMark`, `activeKind`, `caution`, `warnings`
  and, for bytes starting `%PDF-`, `activeContent`.
  `src/export/untrusted_file.rs` is the one place for a file written out
  of an export: `mark_origin` (Windows `Zone.Identifier` stream with
  `ZoneId=3`, macOS `com.apple.quarantine` through `libc::setxattr`, Linux
  nothing; a failure is reported, never fatal), `acts_when_shown` (the
  extensions that act when shown or opened), `acts_when_shown_in_folder`
  (the fourteen of them a folder view acts on merely by showing them:
  `FOLDER_KINDS`, the shortcuts `lnk`, `pif`, `url`, `website`, `scf`,
  `desktop`, `webloc` and `inetloc`, the search and library descriptions
  `library-ms`, `searchconnector-ms` and `search-ms`, and the themes
  `theme`, `themepack` and `deskthemepack`, in any case after `trim_name_end`;
  both commands write such a file with no extension, the maintainer's
  decision of 15 December 2026), `last_extension`, `type_acts_when_opened`
  (declared types of programs, installers, shortcuts, scripts and
  macro-enabled add-ins, case and parameters ignored), `caution` (the text every
  such file carries, by where it came from, with a PDF's markers),
  `origin_mark_warning` and the fixed texts `ACTIVE_KINDS_TEXT`,
  `ACTIVE_KIND_WARNING` and `FOLDER_KIND_WARNING`. `export document` and
  `export attachment` share it.
  `src/export/attachment.rs` is `export attachment`: local, one
  attachment of one `.msg` (`msg::attachment`) or one item of a `.pst`
  (`pst_attachment`, through `ZipReader::window` and `Pst::attachment`, under
  `catch_unwind`), by its index in the order the reader lists them, after the
  index of each attached message that holds it (`--index 2.1`), written into an existing `--out` directory that
  is not a link, whatever its kind (the maintainer's decision of 15
  December 2026); the file is named from the entry (for a PST item, whose
  file's name can hold an address, `pst-<part number>-<position>-<item>`) and
  index, never the attachment's name, with the extension `Extensions::of` chooses: the one
  of a kind `kind_of` recognises from the bytes (an image, a PDF or
  plain text), else the attachment's own last extension when it is 1 to
  16 ASCII letters and digits, else none (`extensionKept: false`); a
  folder kind (`acts_when_shown_in_folder`, on that extension or, when
  none is written, on the own one) is written with none and
  `FOLDER_KIND_WARNING`, while a recognised kind's extension, such as
  `.txt` for a text `.url`, is kept. It is
  created new at 0600 on Unix (on Windows it takes `--out`'s permissions;
  no ACL is set), never replaces one, and is marked by
  `untrusted_file::mark_origin`; `activeKind` is set when the extension
  written or the attachment's own is one `acts_when_shown` names, or the
  declared type one `type_acts_when_opened` names, and the result's
  `warnings` are fixed text. `path` can end in the sender's extension. `--item` goes with an `--entry`
  that `join::is_pst_file` names, and with no other. The attachment's name and declared
  type go out only as `attachmentName` and `declaredType`, which
  `--wrap-untrusted` wraps.
  `src/export/read.rs` is `export read`: local, a terminal stdout refused,
  each `.msg` of each items zip read in memory through `ZipReader`, and each
  item of each `.pst` file through `pst::with_pst` on the reader thread
  (`Walk::pst`, each read under `catch_unwind`; the workers run
  `RawItem::finish`), and
  written as one JSON Lines record (or one `--json` document), exit 4 when
  any item has an error, an item has no report row, an `--entry`, `--item` or
  `--immutable-id` matched nothing, `MAX_RUN_ITEMS` were read
  (`TooManyItems`), or for `export index`'s reasons. Every zip is opened through
  `export::index::Parts` (part names from `manifest.json`, never from an
  uncompared `recovered` entry, which is a warning) and checked,
  and `--report` read whole through `export::index::read_report` under the
  built-in report limits, before anything is written. It is the pipeline
  of `docs/SPEC.md` section 4.11 under `std::thread::scope`, never tokio:
  one reader thread (which builds each `ZipReader` from the file opened
  first, so `ZipReader` never crosses threads) joins each `.msg` to its
  row, applies `--entry`, `--immutable-id` and the filters, and takes one of
  `2 × --jobs` permits from a `crossbeam-channel` before each `.msg`,
  `--jobs` workers parse under `catch_unwind` (a panic is that item's
  `cfbInvalid`), and the command's own thread puts records back in zip
  order, drops `--thread-dedup` repeats (`thread_key`), writes them and
  returns each permit after its item is written. The output must stay
  byte for byte the same for every `--jobs`. Under `--thread-dedup` the
  pipeline (`pipeline`) runs twice: `count_copies` counts the repeats and
  writes nothing, then `write_in_order` gives each kept message without an error its
  `copies`; `--dedup` runs it twice too, with the first pass reading each
  message again under `ParseOptions::DIGEST` for `MsgItem::digest` and the
  second writing `heldIn` (`Copies`, `tests/several.rs`); without either flag the summary says how many records it would
  drop. `msg::parse_msg_with` takes
  `ParseOptions`: the body wanted (`--body`), the transport headers, and
  `match_text`, which also reads the text body (`MsgItem::match_body`)
  and the HTML's link targets for matching.
  `src/export/hits.rs` is the `Matcher` of `--match` and `--match-query`
  (the query's words and phrases outside `NOT`, through `kql::parser`,
  and whether a miss is decidable; the `--match-weak` terms, which never
  mark a record; and the `--near` terms with `--within`, through
  `Matcher::with_near` and `near_found`, which measure word distance in
  each string of the body field): `read.rs`'s `mark` runs it in the worker, field by
  field, and sets `localMatch`, `matchedTerms`, `matchedFields`,
  `matchCategory`, `nearMatched` (`Evidence::near`) and `weakFields`, returning the `Evidence` whose `Category` the summary
  counts by field (`docs/SPEC.md` section 4.11, "Counting by field");
  the writer marks a record that could not be read `unchecked` and
  counts the marks, categories and `--near` counts after the Copilot exclusion and before
  `--thread-dedup`, with `matchSummary` in the `--json` envelope.
- `src/pst/` reads Unicode `.pst` files (MS-PST; `docs/SPEC.md` section
  4.12) over any `Read + Seek`, for `src/export/pst.rs`: `crypt.rs` the
  block encodings and checksums, `ndb.rs` the header, B-trees, blocks and
  sub-nodes (each page and block checked for place, checksum, signature and
  id; levels fall by one; a block used twice in one tree is refused),
  `ltp.rs` heaps, property contexts and tables, and `mod.rs` the store
  (`Pst::list`, `message_id`, `item`, `attachment`). `list` ends with the
  file's own node index, so an item no folder gives is listed with no
  folder, and counts folders not read and hidden items. Every read is
  charged to a `Budget` first; a budget passed is `PstError::TooLarge`. An
  item leaves as a `RawItem`, owned and `Send`, whose `finish` chooses the
  body through `msg::Bodies`, as for a `.msg`. Every `PstError` text is
  fixed. Never read past an error in a list or table: count it or fail.
  `tests/support/pstgen.rs` writes the test files.
- `src/zipread.rs` opens report zips under `ZipLimits` (entries, bytes per
  entry and in total, and a 1,000:1 ratio checked past 1 MiB, all counted
  on bytes read), refusing a name that fails `enclosed_name()` as
  `HostileZip`; nothing is extracted. `src/report/` reads the files:
  `source.rs` (`Source`: a zip, or for `parse` alone a folder of an
  unzipped report's files, its own regular files under the same entry and
  byte limits, no link followed, `ReportFolderRefused`; of two files of
  one kind the first by name is read, from a zip too),
  `csvread.rs` (flexible records, the byte-order mark, a per-record byte
  budget, `RecordTooLarge`), `estimate.rs` (Locations, Statistics errors,
  their union as failed locations, `Collection`), `summary.rs` (Summary
  groups split at blank lines outside quotes, known keys, Settings),
  `items.rs` (the `Items_N_*.csv` files, and the `Items_N-*.csv` of an
  add to a review set's report, in order of `N`, two of one `N` refused
  as `NotAReportZip` with fixed text, read a byte
  record at a time; the key by Internet message ID, Immutable ID or a
  SHA-256 of five fields; `Filters`; `Dedup`, with copies, interned
  distinct `Location ID`s and `TooManyUnique`; `Tally::absorb` and
  `Dedup::by_kind` for several reports read as one set with `--also`; `is_thread_id` and
  `is_address_list`, the senders that name no person; `is_copilot_class`,
  the Copilot conversations every local reader leaves out unless
  `--include-copilot`), `profile.rs` (the
  profile of section 4.8 over `Dedup`'s unique items: `Identity`, the
  `identity` section of `config.json` with one-step domain aliases,
  `top_setting` for `defaults.top`, sender normalisation, Teams items by
  the `IPM.SkypeTeams.` class prefix, and UTC buckets with ISO weeks), and
  `mod.rs`
  (`ReportFiles`, the zip's `Kind`, `ReportLimits` from `limits`).
- `src/kql/` is the guard of `docs/SPEC.md` section 6.3. `lexer.rs` lexes
  each restriction (`participants:…`, `subject:…`, `kind:…`, `sent>=…`,
  `date>=…`, and `itemclass:` with the one value `lexer::COPILOT_CLASS`,
  which `commands::action::CopilotAsk` reads for the plans) as one token with its value checked, and reports every
  refused construct in one `KqlError` (`others`, at most `MAX_PROBLEMS`),
  and `NEAR(n=N)` as one `TokenKind::Near` (N 1 to `MAX_NEAR`; a refused
  `NEAR(…)` or `ONEAR(…)` is passed over whole through `Lexer::resume`);
  `parser.rs` is the recursive-descent parser, with nesting bounded at 64,
  and `Node::Near` (two word or phrase leaves, the whole query or the whole
  of a group, never a chain), which every rule reads as the `AND` of its
  operands, and `near_pairs` (`NearPair`, columns only); `classify.rs` holds
  the eight classification rules (rule 7 looks words up in the bundled
  `common-words.txt`, from SCOWL by `tests/scripts/common-words.py`; its
  licence is in NOTICE), the address pattern and
  `BUILT_IN_GENERIC`, which `docs/safety.md` and `docs/SPEC.md` reproduce
  between `built-in-generic-list` markers (a test compares the three);
  `guard.rs` holds `GuardConfig`, the verdict (`analyse`), `participants_warning`
  (a Teams query held only by several participants, for `kql` and the plans),
  `near_lines` and `near_lines_of` (a plan line per `NEAR` pair, by
  columns, in `search create`, `estimate`, `report`, `export create` and
  `review-set add`), `NEAR_SCOPE` (`kql`'s note) and `enforce`,
  the entry point for write commands, whose `--allow-generic` needs a
  non-blank reason and never covers a parse error, and which refuses a
  `NEAR` pair with `NearNeedsNamedSources` under any override but
  `Override::Named`; `build.rs` turns the
  query flags into KQL that goes through the same parser. A refusal names
  a column and the construct, and quotes only ASCII punctuation, never a
  word or value from the query. A web address (`http://` or `https://`,
  as `redact::urls_in_text` detects one) is refused anywhere in a query,
  so `kql` never prints a URL and prints its JSON `kql` as given.
- `src/model/wire.rs` holds the wire records (`CaseRecord`,
  `SearchRecord`, `HoldRecord`, `ReviewSetRecord`, `OperationRecord` and its typed details), each read field
  by field from the JSON so that no field is required and a field of the
  wrong type is `None`; each keeps the JSON it came from in `raw`.
  `src/model/valid.rs` holds the validated inputs (`CaseKey`, `SearchKey`,
  `HoldKey`, `ReviewSetKey`,
  `CaseRef`, `SearchRef`, `PollTarget`). `src/model/requests.rs` holds the
  request bodies (`CreateCase`, `CreateSearch`); a search's
  `dataSourceScopes` is `AllTenantMailboxes`, which serialises only as
  `allTenantMailboxes`.
- `src/poll.rs` is the wait of `docs/SPEC.md` section 4.6, over any
  `Polled` record (an operation until it finishes, a case until it is
  closed): one
  deadline over reads, sleeps and retries (a read in flight is abandoned
  with tokio's timer), the interval schedule, a 404 grace only for a
  fresh submission, and Ctrl-C through `Env`'s `Interrupt`. A read that
  fails with no response, 429 or 5xx, including a `Retry-After` longer than
  `GraphClient` waits for, does not end the wait; the next read comes
  after the interval or the `Retry-After`, whichever is longer, and a
  warning gives the code, HTTP status and any `Retry-After`, or why no
  complete response came back, never Graph's message.
  `Poller::until_gone` is the release's wait: it ends only on 404
  (`GoneEnd::Gone`), continues on 200 and on those transient failures,
  and ends with any other error; `TimedOut` and `Interrupted` carry
  `present`, true only when the last completed read returned the record.
- `src/env.rs` defines `Env`: stdout and stderr (each through the
  Redactor), terminal detection, the configuration directory override
  (`PURVIEW_CONFIG_DIR`) and the `PURVIEW_*` variables that give flags their
  defaults. `Env::production()` captures those variables once; Clap never
  reads the process environment, so an in-process test does not depend on
  the shell that runs it. `Env::in_memory()` sets none. `Env` also carries
  the identity-platform base URL, the credential store and the clock:
  production uses `https://login.microsoftonline.com`, the operating-system
  keyring and the system clock; `Env::in_memory()` uses an unreachable
  `.example` host, an empty `MemoryStore` and a `ManualClock`, and tests
  point the base URL at a wiremock origin. It also carries the
  identity-platform request timeout and a test-only `login_write_fault`,
  always `None` in production, that makes one of `auth login`'s writes
  fail, and the per-account locks (`AccountLocks`) that serialise login,
  logout and refresh commits across processes; `Env::in_memory()` has none
  until a test sets them. It carries the `Interrupt` that ends an operation wait (tokio's Ctrl-C
  handler in production, a `ManualInterrupt` that tests fire in
  `Env::in_memory()`), the `Input` a write's `Apply? [y/N]` answer is read
  from (standard input in production, a `ScriptedInput` with no answers in
  `Env::in_memory()`), and the `BrowserOpener` that
`auth login --browser` uses (the system browser in production, `NoBrowser`
in `Env::in_memory()`, and the harness's `ScriptedBrowser`, which plays the
redirect against the loopback listener, in flows) and that sign-in's
timeout. It carries the Graph base URL (`origin::GRAPH_BASE` in production,
  an unreachable `.example` host in `Env::in_memory()`, and the harness's
  Graph mock in flows), whose origin is the only one Graph requests go to.
  It carries the download host rule (`DownloadRule::production()`
  everywhere but flows, which allow `http` and any port), the host names
  resolved to mock listeners for downloads (empty in production), the
  download idle timeout, the data directory root (`None` in production,
  for the platform's own; an unusable path in `Env::in_memory()`, so a test
  must set one), the test-only `download_faults`, always off in
  production, and the test-only `export_read_probe`, the hooks that flow
  12 uses to watch `export read`'s window, also always off.
  `Env::production()` reads no
  environment variable that could change an endpoint, so the release binary
  has no test path that could send a token to another host.
- `src/auth.rs` holds the device-code flow, the browser flow (authorization
  code with PKCE on a `http://localhost:<port>/callback` listener bound on
  `127.0.0.1` and, when possible, `::1`; only an answer carrying the sign-in's
  `state` ends the wait), refresh-token redemption for
  Graph and for the Purview eDiscovery app (the download token), and the
  account claims from the id token. OAuth errors keep only the
  allow-listed fields of `docs/SPEC.md` section 6.8, redacted.
- `src/token.rs` defines `SecretString`, `GraphToken`, `DownloadToken`, the
  stored `Credential` (stamped with the app registration that issued it,
  which every refresh uses) and the `TokenProvider` trait. `StoredTokenProvider`
  refreshes lazily, shares one refresh per process behind a
  `tokio::sync::Mutex`, writes every refresh to the store before using it
  (a refused write is the command's error, and the provider reads the
  store again before its next redemption in case the write took effect),
  refuses a refresh that changes
  the Graph permission set, and registers every secret it sees with the
  Redactor.
- `src/secrets.rs` is the `CredentialStore` trait, `KeyringStore` (Windows
  chunking and lock, macOS label, Linux keyutils) and the in-memory
  `MemoryStore` tests use.
- `src/error.rs` defines `PurviewError` and `metadata()`, which gives the
  JSON error code and HTTP status.
- `src/panics.rs` is what a panic may print. `main` calls `install`,
  whose hook prints nothing for a panic inside `panics::caught` and, for
  any other, one fixed line with the source location, never the panic's
  message, which can quote text being read. Catch a panic only with
  `panics::caught`; a test refuses any other catch in `src/`.
- `src/output.rs` implements tables, `--plain` tab-separated values, the
  JSON envelopes and terminal sanitisation.
- `src/config.rs` reads and writes `config.json` atomically, refuses
  links (on Windows, any reparse point) at the configuration directory, the
  accounts directory and the file, keeps files at mode 0600 and directories
  at 0700 on Unix, keeps keys it does not read, and refuses to save a
  secret. On Windows it relies on the profile directory's default ACL. It
  also reads, lists and removes the `accounts/<email>.json` files with the
  same link and mode checks, and resolves the data directory for
  downloads.
- `src/redact.rs` defines the `Redactor`, `RedactingWriter` and
  `redact::url`, which keeps only the query values of `$top`, `$select`,
  `$filter`, `$expand`, `$skiptoken` and `downloadType`; on a directory
  read (`/v1.0/users…`, as `redact::directory_read` tells one) it also
  withholds the `$filter` and `$skiptoken` values and every path segment
  after `users` that is not an object id, since they name a person or may
  encode a name. Group reads withhold the filter, the skip token and all
  group keys, including GUIDs.
- `src/sources.rs` is a search's named sources: `SiteUrl` (the one form
  a site or OneDrive URL is compared in, and its allowlist, applied to the
  text as given by `parse` and `from_graph` alike: `https://`, an ASCII
  host, path segments of `[A-Za-z0-9-._~]`, no dot or empty segment, no
  `%`, port, query or fragment, and `shown_as_sent`: a domain host, an
  unchanged `url` round trip and an unchanged `redact::shown` display,
  which `from_graph` also needs of the raw text Graph gave;
  `is_onedrive`, `/personal/<one segment>`; `usable_address`, the address
  allowlist that `mail_address` and `holds::held` share),
  `Intended` and `IntendedList`
  (people’s mailboxes, teams, OneDrives, then sites; at least one person or team, no repeats), the list as written
  into a description (`render`, `find`, `Found`) and the comparison with
  a search's `additionalSources` (`differences`, `is_present`), which
  names sources by kind and position only.
- `src/origin.rs` defines `Origin` (scheme, host, effective port; no
  origin for a URL with user information or a trailing-dot host) and
  `GRAPH_BASE`.
- `src/routes.rs` defines the id types, `DirectoryKey` (a full address
  or an object id, one segment below `/users`), `ReadRoute` (every Graph
  read, each a `GET`, the directory reads `Groups`, `Group`, `Users` and `User` among them),
  `HoldId` (opaque, 1 to 128 characters, no white space, control or
  invisible character, `/ \ ? # % { }`, no leading `-`, never `.` or
  `..`, nothing trimmed, and shown as it is (`commands::shown_as_sent`);
  opaque for reads, while a create's answer must
  also pass `is_hyphenated_guid`, the form observed in PR 8.0a),
  `ReviewSetId` (the same rules, opaque), `LegalHold`, `ReviewSets`,
  `ReviewSet` and `ReviewSetQueries` among the reads, `WriteRoute` with
  `WriteRoute::all()` and `WriteRoute::method()` (a `WriteMethod`,
  `ReleaseHold` the only one that is not `Post`), `Query` and
  `build_url`, which encodes each path segment on its own and refuses
  `.`, `..` and empty segments.
- `src/graph.rs` is `GraphClient`, the only Graph transport: `get`,
  `get_page`, `list` (paging, with paging links to the collection's own
  path only, `routes::same_list_path`: a hold or review set id that is
  not a GUID compared exactly, every other segment, GUIDs included,
  ignoring ASCII case) and `list_partial` (the pages read before one failed or
  whose paging link was refused, with the failure, for reconciliation
  and for reads that report how far a list was read), the origin and base-path check on every
  request and paging link, the retry loop of `docs/SPEC.md` section 4.3
  (with `Retry-After` honoured up to 60 seconds; a longer one ends the read
  with Graph's error), the 8 MiB body limit and the Graph error allow-list.
  Every request method takes the command's stderr for `--verbose` lines.
  A token the provider cannot supply is `PurviewError::TokenUnavailable`,
  so a caller can tell a broken sign-in from Graph's answer. `send_write`
  takes a `safety::ApprovedWrite` and sends its one request (the method
  from `WriteRoute::method()`, the only `.delete(` call in the crate) with
  the planned bytes, its token valid for five minutes, never again: a refused
  connection is `GraphUnreachable` (nothing sent), a 4xx is Graph's error,
  and no answer, a timeout, 429, a 5xx or an unreadable 2xx is
  `WriteOutcomeUnknown`. A write with no body sends `Content-Length: 0`
  and no `Content-Type` (Graph answers 411 without the length, Observed
  on a case's close; on the release, Not checked).
  The trace records the POST body.
- `src/safety.rs` is `WritePlan` (the body serialised once, the SHA-256 of
  method, path and body, effects, warnings, preflight), `decide` (dry run,
  `--yes`, the `Apply? [y/N]` prompt, or the typed name a plan asks for,
  through `Env`'s `Input`, exit 3 as
  `ConfirmationRequired` or `Declined`), `expected_digest` (the check of an
  `--expect-digest` value; a command returns it from
  `WriteCommand::expected_digest`, and `cli`'s runner exits 3 with
  `DigestMismatch` instead of calling `decide` when the plan's digest
  differs; a dry run prints the plan with a warning and exits 0; a plan
  with `requires_digest`, the release's, is approved under `--yes` only
  when `ApprovalSettings::expected_digest` matches, else
  `NotApplied::DigestRequired`, also when no one can be asked;
  `subject_digest` is its digest),
  `ApprovedWrite`, which only
  `approve` builds from an `Approval` only this module makes, and the
  `WriteCommand` trait (`check`, `plan`, `applied`, `reconcile`, which
  returns `Reconciled`: candidates by id, and notes). `check`
  gets the `WriteSettings` (`naming`, `guard` and the report limits from
  `config.json`); `plan` returns `Planned::Write(WritePlan)` or, when
  nothing needs to be sent, `Planned::Existing` (printed as `{"applied":
  false, "plan": null, "result", "reused": true}`). A plan may be
  `blocked`: a dry run prints it, any other run fails with
  `ConcurrentOperation` before anyone is asked. `plan` and `reconcile` get
  a `Preflight` (the Graph client, the signed-in account, shared, stderr
  and the clock), never `Env`, so a command cannot touch the terminal
  state, the approval input or the prompt. `applied` runs after the one
  send, when the approval is spent: it gets `After` (a `commands::Session`
  and, when `downloads()` says so, the download client) and returns
  `Applied::Result` (with exit-4 reasons, printed as the envelope's
  `outcome`) or `Applied::Produced` (its own document, such as the wait
  deadline's exit 5). `cli`'s `write_command` runs one: `--no-write`, the
  settings and `check` before sign-in, then the read-only check on the
  credential's `access`, then preflight, decision, send and output.
  `cli::execute_write_with` (`#[doc(hidden)]`) runs a `WriteCommand` with
  the global options, for the framework tests in `tests/writes.rs`.
- `src/naming.rs` parses and renders the `naming` templates of
  `config.json` (`docs/SPEC.md` section 5.5); an unknown variable is
  refused without being repeated.
- `src/download.rs` is `DownloadRule` (the host pattern of `docs/SPEC.md`
  section 4.7), `DownloadClient` (the download token and
  `X-AllowWithAADToken` only, only a `200` taken as a file, same-origin
  redirects followed by hand, no
  decompression, streaming with SHA-256 under the size limits, reqwest's
  `read_timeout` as the idle timeout), and publishing: a `.part` file, the
  length and zip central-directory checks, then a hard link (or a rename
  under `--overwrite`). Never turn a `reqwest::Error` into an error with
  `?`: its message names the URL. `src/download/names.rs` makes local file
  names (section 4.7.1); `src/download/manifest.rs` is `manifest.json`.
  `src/commands/download.rs` holds the directory lock (`DirLock`) from
  reading the manifest to its last write, plans every file before any
  download request (`Planner::plan`: an entry is reused only when it is
  of this file and action, matches the file, gives Graph's current
  `size` when Graph gives the length, and is not an uncompared
  `recovered` one), then runs `compare` for each file found that no
  trusted entry reaches and that passes the local checks: it downloads
  it again to a `.part` file and records the file found (`recovered`,
  `compared`) only when length and SHA-256 match, else `TargetExists`,
  never replacing it, and dropping every entry that reached it. A
  comparison the server refuses with a 4xx other than 401 and 403
  (`PurviewError::is_file_link_refused`, an expired link among them)
  leaves the file kept with no entry (`Plan::Unverified`) and an exit-4
  reason by position, and the other files are still handled. A
  Ctrl-C during the comparison's hash records nothing
  (`download::fired`); the listener is polled again after planning and
  before `fetch` returns, so a Ctrl-C while reused files are hashed is
  exit 130. The comparisons all run before any new download.
  `fetch` takes the caller's Ctrl-C listener, so `export create` keeps
  one across both fetches and the count; readers that reopen a download
  by path check `Done::unchanged` after reading it (`report --profile`
  through `Finished::evidence_digest`). Under `--overwrite` the
  replacement's entry, and the removal of any stale entry reaching the
  new file, are written only after the rename.
  `TargetExists` and `ManifestWriteFailed` name a file by its position
  among the files to download, never by its local name. It exits
  4 when a file cannot be downloaded or the operation did
  not succeed, and 130 on Ctrl-C.
- `src/trace.rs` is `TraceSink` (`docs/SPEC.md` section 4.9). Only
  `GraphClient` and `DownloadClient` record, and a download's body never;
  nor the body of a directory read (`redact::directory_read`: `/v1.0/users…`
  or `/v1.0/groups…`), at any status: its records can hold identifying
  information such as `mail`, `userPrincipalName` or `mySite` (Derived),
  and a failed read's error text can quote the address or group key
  (Assumption); only its length is kept.
  Token-endpoint exchanges are never traced. The sink counts the files it
  wrote and those it could not; `cli`'s `open_trace` keeps it in `Env`
  (`trace`), and `drive` ends a traced run with `TraceSink::summary` on
  stderr, whatever the outcome.
- `build.rs` records the target triple for `purview version`. The release
  workflow sets `PURVIEW_BUILD_COMMIT`, and so does `contrib/install.sh`.
- `tests/cli.rs` holds offline process contracts (`assert_cmd`);
  `tests/flows.rs` runs whole commands in-process through `execute_with`
  against wiremock, with the harness and canary scanner in
  `tests/support/` and hand-written fixtures in `tests/fixtures/`;
  `tests/reads.rs` runs the read commands the same way, with the
  sign-in helpers it shares with `tests/flows.rs` in `tests/support/`;
  `tests/downloads.rs` runs `download` against mock download origins whose
  host names match the production pattern;
  `tests/kql.rs` runs `purview kql` in-process with no reachable host;
  `tests/items.rs` runs `parse items` the same way on zips it writes, with
  the 200,000-row timing test ignored by default; `tests/profiles.rs` runs
  `parse profile` the same way;
  `tests/replays.rs` runs whole commands against the exchange sequences of
  `tests/fixtures/exchanges/` through `tests/support/replay.rs`, which fails
  on a request out of order, a body that differs or an exchange never
  requested;
  `tests/graph.rs` drives `GraphClient`, and `Poller` over it, against
  wiremock with a fake token provider; `tests/writes.rs` runs a write
  command that exists only in the test through `execute_write_with`,
  recording every request to the mock Graph and identity platform;
  `tests/creates.rs` runs `case create` and `search create` through
  `execute_with` the same way (flows 1, 2 and 7 of `docs/SPEC.md`
  section 8.5); `tests/sources.rs` runs `search create --person`, the
  directory lookup and the series, `search source add`, and the action
  preflight's named shape through `estimate`; `tests/closes.rs` runs `case close` the same way (flow
  8); `tests/hold_writes.rs` runs `hold create` and `hold source add` (the
  series, with a site, a OneDrive and a team, a site read back with and
  without `site.webUrl`, the site-root and mail-only refusals, the id from the body with `Location` on another origin never
  requested, the 409 refusal with a canary name, the result's exit-4
  reasons, and the checks before and after approval); `tests/hold_releases.rs`
  runs `hold release` (the digest rule under `--yes` and `PURVIEW_YES`, the
  typed hold name, the recheck, the scope refusals, the wait, the unclear
  outcome, the replacement warning, the close notice and the wrapping);
  `tests/holds.rs` runs `hold list` and `hold get` (the lookup and id
  pinning, the scope, the source check, `effective`, and the wrapping in
  both and in `search get`); `tests/review_sets.rs` runs `review-set list`
  and `review-set get` the same way (the lookup and id pinning, the saved
  queries, and the wrapping); `tests/review_set_writes.rs` runs
  `review-set create` and `review-set add` (approval, the preflight and
  recheck refusals, the operation check with the `"0"` echo, the stopped
  runs, `operation get --check` on an add, `download` of an add's file
  shorter than its `size`, cut off, or with no Content-Length,
  reconciliation, the wrapping, `parse` and `case record` leaving an
  add's file alone when found by ids, and `parse items` reading it by its
  path); `tests/review_set_exports.rs` runs `review-set export` (approval,
  the body, the two blocking checks and `--after-running`, the recheck,
  the `Location` forms, the operation check, the report-only download and
  its exit 4, the stopped runs, reconciliation, the withheld message, the
  wrapping, `operation get --check` on an export, and `parse` leaving its
  report alone when found by ids); `tests/records.rs` runs `case record` with a data directory holding
  a hand-written `manifest.json` and an estimate zip built in the test; `tests/actions.rs` runs `estimate` and `operation get
  --check` against the mock Graph and a mock download origin (flows 3, 4
  and 5); `tests/reports.rs` runs `report` the same way, and
  `tests/exports.rs` `export create`; `tests/msgs.rs` runs the `.msg`
  reader and `export read` on items made by `tests/support/msggen.rs`,
  with flow 12 and the memory test (ignored by default; run it with
  `--release`);
  `tests/psts.rs` runs `src/pst/` on files from `tests/support/pstgen.rs`,
  damaged and hostile ones included;
  `tests/joins.rs` runs `export read` with `--report`, the selection,
  the filters and the thread options; `tests/matches.rs` runs `export
  read --match` and `--match-query`; `tests/generated.rs` (ignored)
  writes into `$PURVIEW_FIXTURES_DIR` the items zips that the
  `msg-crosscheck` and `pst-crosscheck` CI jobs read, with their reports and
  an estimate zip for the release smoke test;
  `tests/indexes.rs` runs `export index` on items zips and reports it
  writes; `tests/documents.rs` runs `export index`, `export read` and
  `export document` on exports holding documents (a `.zip`, a `.csv` and a
  `.pst` among them) beside `.msg` items, entries with no, a dotted or a
  long extension, and the origin marker and active-kind warning under
  `#[cfg]` per platform;
  `tests/write_allow_list.rs` scans `src/` and `build.rs` for HTTP write
  methods, and allows a POST to be built only in `send_write` and the
  identity client, the release's word only in the production code of
  `src/routes.rs` (twice at most) and its call once in `send_write`; `tests/fixture_lint.rs` is the public-data lint;
  `tests/man_page.rs` checks that `docs/purview.1`, the manual page, names
  exactly the flags of the Clap tree (`cli::command`), and that each
  command's SYNOPSIS lists exactly its own flags. A change to a flag
  needs the same change in the page; check it with `mandoc -T lint`.
  The page describes the current build only: no version numbers, and no
  wording such as "no longer", "as before" or "an earlier release".
  History goes in `CHANGELOG.md`.
- `contrib/resign.sh` gives local macOS builds a stable signing identity.
  `contrib/install.sh` tests, builds, signs and installs the per-user
  `~/.local/bin/purview`. It keeps a `PURVIEW_BUILD_COMMIT` it is given
  and otherwise sets it to the checkout's `HEAD`, with `-dirty` when
  `git status --porcelain` prints anything; it sets nothing when git
  fails or the script's repository root is not the top of a checkout.
- `contrib/create-purview-app.sh` creates or updates the app registration,
  its service principals, assignments and consent grants under the
  contract in `docs/SPEC.md` section 5.2: a dry run by default, `--apply`
  to change anything, each change sent once and read back when its
  outcome is unclear. It must run under macOS's `/bin/bash` 3.2 and needs
  only `az`. Long `az` output goes to `awk`, `sed` and `grep` through
  here-strings, never a pipe into a reader that can stop early: under
  `pipefail` the writer's SIGPIPE would end the script without a message.
  `tests/scripts/create-purview-app-test.sh` runs it against the fake
  `az` in `tests/scripts/fake-bin/` (Python 3). The fake answers only the
  command words, options, queries and body fields the script sends, from
  a JSON state file. It refuses duplicates as Graph does and logs each
  call as one JSON array; any other call exits 99. `tests/scripts/azlog.py`
  reads that log for the harness. A change to a query or a body in the
  script needs the same change in the fake.
- `.github/workflows/release.yml` builds, signs, notarises, attests and
  publishes the release archives when a `v*` tag is pushed; the tag must
  equal `v` plus the `Cargo.toml` version. `.github/scripts/macos-signing.py`
  is its signing helper, and `docs/macos-signing.md` lists the GitHub
  settings it depends on. Its `fixtures` job runs `tests/generated.rs`,
  and `.github/scripts/smoke-fixtures.sh` runs the local commands on those
  fixtures from each unpacked archive and from both signed macOS ones,
  as CI's `test` job does on each platform's release build. The macOS jobs
  run on the maintainer's own runner, an arm64 Mac with a clean virtual
  machine per job, when the repository variable `MAC_RUNNER` holds its
  label; without it, and for forks and bots, they run on GitHub's. GitHub's
  Intel image cannot run the arm64 build, so there only
  `verify-apple-silicon` does, for which the release does not wait;
  a change to a smoke-tested command's exit code or output needs a change
  there. The Homebrew formula lives in the separate
  `aberoham/homebrew-tap` repository, which reads new releases by itself.
- `.github/workflows/audit.yml` runs `cargo audit` on `Cargo.lock` each
  day, and on a pull request or push to `main` that changes `Cargo.toml`,
  `Cargo.lock` or the workflow. It fails on a RustSec vulnerability; one
  it ignores is named there with the reason it does not apply. A yanked
  or unmaintained crate is a warning in its log.
- `.github/dependabot.yml` asks Dependabot for weekly version updates of
  the actions the workflows pin and of the Cargo dependencies, grouped.
  Dependabot opens its pull requests itself, so the two reviews below
  run after one opens and before it is merged; the checks are as for
  any other.

`docs/SPEC.md` section 4.1 lists the modules later pull requests add. Put new
code where that layout says.

Code copied from `aberoham/ms-entra-cli` (`output.rs`, the `config.rs` file
handling, `secrets.rs`, the device-code and token-endpoint parts of
`auth.rs`, `release.yml`, the signing helper and its test, and the two
`contrib/` scripts) is
maintained separately in each repository. When fixing a bug in copied code,
check whether the other repository needs the same fix.

## Command and output contracts

- Human output is the default. `--json` prints one document,
  `{"results": …, "count": …}`; `--results-only` prints `results` alone.
- A failure exits 1. Under `--json` it prints
  `{"error": {"code", "status", "message"}}` on stdout and nothing on
  stderr; otherwise `Error: …` goes to stderr and nothing to stdout.
- With `--trace`, once the trace directory has been opened, stderr also
  holds the trace warnings and, as its last line, the trace summary
  (`trace: N exchanges recorded in DIR, one file each`), under `--json`
  and on a failure too; both show the directory, sanitised. A directory
  that cannot be opened leaves stderr empty under `--json`. Stdout is
  unchanged.
- One exception: `auth login` writes its interactive sign-in text (the app
  registration line and the device-code prompt) to stderr in every mode,
  `--json` included, because the person signing in must see the code. Under
  `--json`, stdout still holds exactly one document, and a failure after
  the prompt still puts its error document on stdout.
- A second exception: `kql` with a query that is not narrowed (exit 1,
  `GenericQuery`) prints its report first, because the report is what the
  command is for. In a table the report goes to stdout and `Error: …` to
  stderr; under `--json` the one document is `{"analysis": …, "error": …}`,
  whatever `--results-only` says, so `error` is where every failure puts
  it. `KqlNotUnderstood` and every other failure follow the general rule.
  The write commands' guard refusals are plain errors.
- An explicit flag given a blank value (`--account ""`, `--client-id ""`,
  `--tenant-id ""`) is an error, raised before any fallback, configuration
  read or network call. An empty `PURVIEW_*` variable counts as unset.
- Argument errors, including Clap's and an invalid `PURVIEW_*` value, follow
  the same rule. Their code is `CommandFailed`; the human form is `Error: `
  and the message, then Clap's usage. `--json` before a `--`, or
  `PURVIEW_JSON=true` without `--plain`, asks for the JSON shape. `--help`
  exits 0 on stdout.
- If stdout cannot be written or flushed, the command exits 1 with
  `Error: could not write to standard output: …` on stderr, whatever it
  printed before. No second JSON document follows a partial one.
- `operation get` exits 4 when the operation finished without
  succeeding, 5 at the `--wait` deadline and 130 on Ctrl-C, in the shapes
  of `docs/SPEC.md` section 3.3; exit 4 prints the whole envelope even
  under `--results-only`. A write that is not approved exits 3 with
  `{"plan", "applied": false, "error"}`, whole even under `--results-only`;
  a write that ran, or a dry run, prints `{"results": {"applied", "plan",
  "result"}, "count": 1}`. The JSON Lines (JSONL) commands arrive with the
  pull requests that need them, as written in section 3.3.
- Every string from the tenant or a file goes through `sanitize` or
  `sanitize_multiline` before it reaches a terminal. JSON keeps the original
  value, apart from two changes. Every URL is redacted as in the trace (a
  string that is one URL keeps only its OData options; a URL in other text
  keeps only scheme, host and path; an object key holding a URL is
  redacted too, and two keys that become one keep both values, the second
  as `<key> (2)`), and `--wrap-untrusted` wraps every
  string under a key in `output::UNTRUSTED_KEYS`, at any depth, except, in the
  document of a write whose plan is marked `WritePlan::with_own_text`
  (`case create`, `review-set create`, and `search create` without
  sources: a body made from
  flags, the `naming` settings of `config.json` and the signed-in
  account's address alone, which are the operator's own), a string that
  holds no web address and is equal to the one the request
  body has under the same key of `output::SENT_KEYS`. Never mark a plan
  whose body can hold text read from the tenant. Human views
  put tenant text through `redact::shown` once, before it is sanitised or
  cut.
- A read command's JSON `results` is Graph's record as it came, with those
  changes. Keys the tool adds are ones Graph does not use on that record:
  `actionSource` on `operation list` entries (and `resolveError` on one
  that `--resolve` could not read), `collection` on `operation
  get` (and `settings`, as `estimate` shows it, when `--check` read an
  estimate's Settings file; otherwise the key is absent from an estimate's
  record), and the three source lists that `search get` adds under Graph's
  navigation property names, replacing any list Graph sent inline, when
  the list reached its last page; otherwise the key is removed.
  `review-set get` adds `queries` by the same rule. `operation get` on an
  export whose `exportCriteria` includes `partiallyIndexed` adds
  `optionsEcho` (`read`, or `unverified` when `additionalOptions` holds
  `unknownFutureValue` or is not a string). `hold list` gives
  each hold's record as its read by id returned it; an entry it could not
  read is the list's, without `status`, `contentQuery` and `isEnabled`
  (the list answer leaves the first two `null` and empty, Observed), with `readError`
  (`{"code", "status"}`). `operation get` on a
  review set's export adds `reviewSetId` (the id Graph gives, else `null`),
  `relationships` and `collection`. `operation get` on an
  add to a review set adds `reviewSetId`, `searchId` (each id Graph gives,
  else `null`) and `relationships` (`read` or `unread`). `hold get`
  adds `userSources` and `siteSources` by the same rule, and `scope` (with
  `scopeReason` when it is `null`), `sourceCheck` (when the description
  holds a hold list; `null` when it holds a malformed one) and
  `effective` with `effectiveReasons`.
- Diagnostics never repeat an argument value (`--select`, `<op>`, a case or
  search name, `--account`, a `--client-id` or `--tenant-id` that is not a
  GUID, or the `PURVIEW_*` variable behind any of them) or tenant text: a
  pasted value could be a secret. They name the flag or variable instead. A
  stored account's own address, and an app registration that has passed the
  GUID check, may be shown; the sign-in notice prints the registration on
  purpose. One more exception, decided in #202: the `download` command that
  `download_command` (`src/commands/action.rs`) prints when an export's
  content parts are not fetched repeats the `--out` path given, made
  absolute. The path is the operator's own, and without it the command
  would download into another directory.
- Every sink writes through the Redactor: stdout and stderr through `Env`,
  and later trace files and the download manifest. Never write to
  `std::io::stdout()` or `std::io::stderr()`, or use `println!` and
  `eprintln!`, in command code. Pass `Env`'s writers instead. The one
  exception is the panic hook of `src/panics.rs`, which has no `Env` and
  writes fixed text.
- JSON is redacted as a value (`Redactor::redact_value`) before it is
  serialised, because escaping can hide a secret from byte-level matching.
  The serialised bytes are then checked; a match left outside string
  contents (a number, say) cannot be redacted without breaking the JSON,
  so the document is not printed and the command exits 1 with an error
  document, or with `Error: …` on stderr if that document matches too.
  `Outcome::stdout_value` is always the document actually printed. The
  writers redact the bytes again. `RedactingWriter::flush` keeps back
  any tail that could still become a match, and `finish` drains it;
  `execute_with` calls `finish` on both streams and checks the result.
- `config.json` never holds a secret: `Config::save` refuses to write a
  value the Redactor recognises.

## Transport guarantees

These rules apply to Graph and to downloads. Do not weaken them.

- Requests go only to an exact origin: scheme, host and effective port. The
  Graph origin is `https://graph.microsoft.com:443`, and Graph requests must
  also lie below `/v1.0/`. Paging links and polling URLs are checked
  against both too, and a paging link must also keep to the collection's
  own path.
- Graph redirects are disabled. Downloads follow only same-origin redirects,
  at most 3, and refuse any other with `CrossOriginRedirect`.
- A GET makes at most 3 attempts, on the conditions in `docs/SPEC.md`
  section 4.3. A POST is never retried automatically, whatever the status;
  an unclear outcome runs the reconciliation and exits with
  `WriteOutcomeUnknown`.
- The download token goes only to the one download origin named by the
  operation; the Graph token never goes there.
- Tokens are never logged, printed or written to a file. The credential
  store is the only place a token persists.

## Write allow list

Every Purview write is a `WriteRoute` variant, and `WriteRoute::all()` is the
fourteen writes in `docs/SPEC.md` section 4.3: thirteen POSTs (create case, close
case, create search, estimate statistics, export report, export result, add
source, create hold, add a user source to a hold, add a site source to a
hold, create review set, add to review set and export review set) and one `DELETE` (release
hold). Each route's `WriteMethod` comes from the exhaustive match in
`WriteRoute::method()`. They are sent
only by `GraphClient::send_write`, which takes an `ApprovedWrite`;
`case create`, `case close`, `search create`, `estimate`, `report` and
`export create` send create case, close case, create search, estimate
statistics, export report and export result, `search create --person`
and `search source add` send add source, `hold create` sends create hold
and then add a user source per mailbox (a person's or a team's) and add a
site source per OneDrive or site, `hold source add` sends one of those two,
`hold release` sends release hold, `review-set create` sends
create review set, `review-set add` sends add to review set and
`review-set export` sends export review set. No `PATCH` or `PUT`;
one `DELETE`, the release of a hold policy. `PATCH` and `PUT` may not exist
in the crate, in code, strings or comments; the word `DELETE` may appear
only in the production code of `src/routes.rs`, at most twice (elsewhere in
`src/`, write "deletes the policy" or build the word from pieces), and the
one `.delete(` call only in `GraphClient::send_write`.
`tests/write_allow_list.rs` scans the source tree for them and for calls
that would choose a method at run time. Adding a write needs a
reviewed design, a change to that test and an update to `docs/safety.md`.
Designed, not built (`docs/SPEC.md` sections 4.3 and 3.5): phase 10 adds two more
`POST`s later (create a saved query, apply tags). Each write pull request adds its routes to the count it finds
and updates this paragraph. Until then the rule above stands.
No route may add custodians or non-custodial data sources;
`AddSource` adds a search's additional sources (a mailbox or a site) only,
and only `CreateHold`, `AddHoldUserSource`, `AddHoldSiteSource` and
`ReleaseHold` touch holds. Their plans are built only by `WritePlan::create_hold`,
`WritePlan::add_hold_source` and `WritePlan::release_hold`;
`WritePlan::new` refuses a hold route and a review-set route; the review-set
plans are built only by `WritePlan::create_review_set`,
`WritePlan::add_to_review_set` and `WritePlan::export_review_set`. `release_hold`'s plan has no body,
a digest from `safety::subject_digest` (the request and the hold as read,
field by field) and `requires_digest`, so `decide` approves it under
`--yes` only with a matching `--expect-digest` (`ApprovalSettings::
expected_digest`), else `NotApplied::DigestRequired` (`ConfirmationRequired`). Two plans hold several requests: a
search with sources (the create, then one `AddSource` per source,
`WritePlan::with_sources`) and `hold create` (the create, then one
`AddHoldUserSource` per mailbox and one `AddHoldSiteSource` per OneDrive or
site), each under one approval.
`ApprovedWrite::split_series` yields the create and a `PendingSources`, which
`bind_sources` fills with the search or hold id from the create's answer (a
hold's only when it is a hyphenated GUID and the answer echoes the query
sent, else `Unbound::NotGuid` or `QueryChanged` and no source is sent; never
from `Location`);
the runner sends them from its one `send_write` call, and the first source
that does not succeed stops the series. A 409 `Conflict` on a hold's create
is `HoldNameInUse` (`WriteCommand::refusal`), and nothing more is sent.

## Credential compatibility

Preserve these so that users do not have to sign in again after an upgrade:

- service name `purview`, key `purview:token:<email>`, macOS label
  `purview — <email>` and description `Microsoft Purview eDiscovery token`;
- the stored JSON shape with `"version": 1`, including the principal's
  `tid` and `oid` and the issuing `client_id` and `tenant_id`, and the
  optional `access` (`read-write` or `read-only`) that decides whether the
  account may write, and the optional `sign_in` id that ties refreshes to
  one sign-in; a credential without them reads as before
  (`docs/SPEC.md` section 5.1);
- the `config.json` and `accounts/<email>.json` shapes (section 5.3).

Tests use an in-memory credential store and synthetic records. They never
touch the real keyring, Microsoft Graph or the identity platform.

## Implementation conventions

- Validate arguments before sign-in or network work.
- Prefer `PurviewError` variants and typed predicates to parsing rendered
  messages. Machine errors keep a useful code and HTTP status.
- Keep asynchronous I/O under tokio.
- Use `wiremock` origins for HTTP behaviour, `execute_with` with an injected
  `Env` for in-process flows, and `assert_cmd` for offline process
  contracts.
- Each claim about the service in docs and comments carries its evidence
  label from `docs/SPEC.md` (Observed, Docs, Derived, Assumption).

## Review before every pull request

Before a pull request is opened, two independent reviewers read its diff
from `main`: Codex and agy (Gemini). The two reviews run in parallel.

- Fix every finding, then verify again with the commands below and a fresh
  review of the changed diff.
- Repeat until a pass finds no regression and no blocker an operator would
  hit in normal use.
- List any edge cases that remain as open items in the pull request body.
- The pull request body states that both reviews ran.

## Merging

A ruleset on `main` refuses a plain `gh pr merge`. The maintainer, who is
the only person working in this repository, granted on 9 December 2026
that an agent may always merge here with `--admin`: once the reviews above
are done and the checks have passed, squash merge the pull request with
`gh pr merge <n> --squash --admin`.

No check is required by the ruleset, so `--admin` merges whatever the
checks say; the agent is the gate. Before merging, run `gh pr checks <n>`
and confirm that `Public data` is listed and successful for the head
commit, and `CI` too unless the change is to Markdown or `docs/` alone,
which `CI` skips. A check that is missing or still running has not passed.
`Apple silicon` is the one exception: a run cancelled with no step run, because
GitHub had no arm64 macOS runner, does not block a merge. A failed test there
does.

The grant covers a reviewed pull request from a branch of this repository
only. It does not cover a pull request from a fork, a push to `main`, a
tag or a release.

## Build directories and disk space

A target directory with debug and test builds takes gigabytes, and by
default every worktree has its own. These rules assume that default: with
`CARGO_TARGET_DIR` set to a shared directory, `cargo clean` would also
remove other checkouts' builds, so clean only a worktree's own `target/`.

Remove them as soon as they are not needed:

- In a worktree made for a pull request, run `cargo clean` as the last
  step, once the commits are made and the checks have passed, and before
  the final report. An agent resumed later rebuilds what it needs.
- The checkout that keeps a release binary for live checks removes only
  its debug and test builds, with `cargo clean --profile dev`.
- Once a pull request is merged or closed, remove its worktree with
  `git worktree remove`, which removes its target directory too.

## Verification

Run these through rustup, so `rust-toolchain.toml` picks the same Rust
release CI uses; a Rust installed another way ignores that file. For ordinary
Rust changes, run:

```bash
cargo fmt --all -- --check
cargo check --all-targets
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release
```

The integration tests are one program, `tests/suite.rs`, so that the tests of
different files run at the same time. Add a new file to its list (a test
fails until you do), and run one file with `cargo test --test suite reads::`.
`fixture_lint`, `generated` and `man_page` stay programs of their own.

The public-data lint alone is `cargo test --test fixture_lint`. For workflow
changes, also run `actionlint` and `zizmor --offline .github/workflows`. For
changes to `Cargo.toml` or `Cargo.lock`, run `cargo audit` with the flags in
`.github/workflows/audit.yml`. For
shell changes, run `bash -n` and ShellCheck. For changes to
`contrib/create-purview-app.sh` or its fake, run
`tests/scripts/create-purview-app-test.sh`, and on macOS also
`TEST_BASH=/bin/bash tests/scripts/create-purview-app-test.sh`; name test
cases as arguments to run only those. `TEST_SCRIPT=<path>` runs the cases
against a copy of the script, which is how to check that a test fails when
the behaviour it covers is removed without editing the tracked file. For changes to the signing
helper, run `python3 .github/scripts/test_macos_signing.py`.
For changes to `tests/fixtures/exchanges/`, run
`python3 tests/scripts/trace-shape.py <trace-dir>` against private traces,
which prints types and the key names a public fixture has, never a value,
and exits 1 when a flow's shape differs. Keep the output of `--show-keys`,
which also names the keys no public fixture has, out of anything published. For changes to that script, run
`python3 tests/scripts/test_trace_shape.py`.
For changes to `src/msg/` or `export read`, run the cross-check against
`extract-msg` on an export you may read, with `export read
--include-copilot`, because the script expects a record for every `.msg`: `uv run
tests/scripts/msg-crosscheck.py <items.zip> <export-read.jsonl>`. It
prints counts only, never a value, and exits 1 when the readers disagree.
On an export, bodies need only be 80% alike; `--strict`, for generated
items, requires equal words, an agreement on every field and none of the
outcomes only real exports explain, and `--expect-error ENTRY=CODE` fixes
which items may have an error.
CI's `msg-crosscheck` job runs it on generated items; to run that locally,
`PURVIEW_FIXTURES_DIR=<dir> cargo test --test generated -- --ignored`,
then `purview export read <dir>/Items.1.001.zip > <dir>/read.jsonl`
(exit 4: one item has an error), then the script on both with
the options in `.github/workflows/ci.yml`. For
changes to `src/pst/`, do the same with `uv run tests/scripts/pst-crosscheck.py
<PSTs.zip> <export-read.jsonl>`, which compares with libpff (`--strict` for
the generated `PSTs.001.zip`), on records read with `--headers`, and with
`--include-copilot` on a real export; `docs/SPEC.md` section 4.12, question
7, says what it covers. A
change to `msggen`, `pstgen` or to what `export read` writes can need a change to
the fixture or the script; `docs/SPEC.md` section 3.5, "Settled in PR
5.3", lists what each covers.

A passing suite does not show that the tenant behaves this way. Report live
checks separately, and update `docs/api-notes.md` with what they observed.

A live check that adds a source does so only to a new search created for the
check, never to an existing one. A mailbox source replaces the tenant-wide
mailbox scope (Derived, `docs/api-notes.md` PR 7.0), the Graph v1.0
documentation lists no call that removes an additional source and the tool's
one `DELETE` releases a hold policy only, and an existing search may be the baseline the check is
compared with. Show every write to the
maintainer as a dry-run plan, and send it only after approval.

Before finishing, inspect `git diff --check` and the whole diff, and make
sure no credentials, tenant identifiers or real data entered tests, docs,
logs or commits.
