# Safety

This page describes how `purview` plans and approves a write, what each
write command changes and checks, and how it keeps a tenant-wide search
narrow. `docs/SPEC.md` section 6 is the full design.

## Plan, approve, send

Every write runs the same steps, in this order:

1. **Before sign-in.** The arguments are checked, and a query given with the
   query flags is built. Then `--no-write` (or `PURVIEW_NO_WRITE=true`)
   refuses the command with `WriteRefused`, and `--select` (or
   `PURVIEW_SELECT`) is refused because a write prints a plan and a result, not
   a table with selectable columns. Next the command reads the sections of
   `config.json` it uses: `naming` and `guard` on every write; `volume` for
   the limits the command checks; `limits` on commands that download;
   `identity` and `defaults.top` on `report --profile`; and
   `defaults.data_dir` on commands that download or check local downloads
   (`case close`). A bad value in any section the command reads stops it before
   sign-in. Finally, the guard checks any query given on the command line.
2. **The session.** The stored credential must record a read-write sign-in and
   carry `eDiscovery.ReadWrite.All` in its stored Graph scope. A `--read-only`
   sign-in, a credential that records no access (such as one stored by v0.1),
   or a read-write credential whose stored Graph scope lacks
   `eDiscovery.ReadWrite.All` is refused with `ReadOnlySession` before any
   request is sent. See `docs/auth.md`.
3. **Preflight.** The command reads what it needs from Graph. Only GET
   requests, and token refreshes from the identity platform, are sent.
4. **The plan.** The account and tenant, the method and path, the body as
   it will be sent, a Secure Hash Algorithm 256 (SHA-256) digest of method,
   path and body, the effects as plain sentences, warnings, and what the
   preflight found.
5. **Approval.**
   - `--dry-run` prints the plan and sends nothing (exit 0). It wins over
     `--yes`.
   - `--yes` (or `PURVIEW_YES=true`) approves. For `hold release` it
     approves only together with `--expect-digest` and the plan's own
     digest, at a terminal or not; without them nothing is sent and the
     command exits 3 with `ConfirmationRequired`.
   - Otherwise, when standard input and standard error are both terminals
     and `--no-input` is not given, the plan is shown on standard error
     followed by `Apply? [y/N]`. Only `y` or `yes` approves. `case close`,
     `hold create` and `hold source add` ask for the case's name instead,
     and `hold release` for the hold's name; only that name, typed as Graph
     gives it or as shown, approves, and a name that shows as nothing is
     confirmed by the case's or the hold's id.
   - Otherwise nothing is sent, and the command exits 3 with
     `ConfirmationRequired`; a declined prompt exits 3 with `Declined`. For
     `hold release` its message names `--yes` with `--expect-digest` from a
     dry run.
   - Every write command takes `--expect-digest <sha256>`, the
     digest an earlier plan printed. When the plan's digest differs,
     nothing is sent, no one is asked, and the command exits 3 with
     `DigestMismatch` and the plan it made; a dry run prints the plan with a
     warning that a run would send nothing, and exits 0. The default name of
     `report` and `export create`
     comes from `naming.export_name` (default `{action} {utc_date}
     {utc_hhmm}Z`), and that of `hold create` from `naming.hold_name`
     (default `Hold {case_short} {utc_date} {utc_hhmm}Z`); each holds the
     time, so a run after a dry run plans another body unless it is given
     the dry run's `displayName` with `--name`; the plan for a person says which options to add. A name or
     description rendered from another `naming` template with a date or time
     variable, such as the default case name's month, changes the same way;
     give it explicitly, or approve the new plan. The digest covers method,
     path and body; for `hold release`, whose request has no body, it also
     covers the hold as read (see "Releasing a hold" below). For `estimate`, `report` and `export create` it does not
     cover the search's query, which the command reads and checks again before
     it sends; `search create` sends the query in its body.
6. **Send.** The approved request is sent once, exactly as planned. It is
   never sent again automatically. Two plans hold several requests, each sent
   in order under its one approval: a search with named sources (see `search
   create` below) and `hold create` (the hold, then one request per source).
   The digest covers every request of the series. If the connection to Graph is refused before
   sending, the command fails with `CommandFailed` (status 0) and nothing was sent. For
   a single-request write (or the create request of a source series), a refusal
   from Graph (a 4xx other than 408 and 429) fails with Graph's error and
   nothing changed, while an unclear outcome (no answer after connecting, a
   timeout, HTTP 408, 429 or a 5xx,
   or an answer that cannot be read) checks what the write may have created and
   fails with `WriteOutcomeUnknown`. In a source series, once the create
   succeeds, a source request that Graph refuses, that has an unclear outcome
   or that fails to send stops the series, reads the sources back and exits 4
   with `SourcesIncomplete` (the search or hold already exists). A hold's
   create refused with HTTP 409 `Conflict` fails with `HoldNameInUse` instead,
   and nothing more is sent.

The code makes the order hard to break. The write allow list (`WriteRoute::all()`
in `src/routes.rs`) has exactly fourteen Microsoft Graph routes, thirteen `POST`s and
one `DELETE`: creating a
case (`POST /security/cases/ediscoveryCases`), closing a case
(`POST …/{case}/close`), creating a search (`POST …/{case}/searches`), adding
an additional source (`POST …/{case}/searches/{search}/additionalSources`),
running an estimate (`POST …/{case}/searches/{search}/estimateStatistics`),
running an item report (`POST …/{case}/searches/{search}/exportReport`) and
creating an export (`POST …/{case}/searches/{search}/exportResult`), creating
a hold policy (`POST …/{case}/legalHolds`), adding a mailbox to it
(`POST …/{case}/legalHolds/{hold}/userSources`), adding a site or OneDrive to it
(`POST …/{case}/legalHolds/{hold}/siteSources`), releasing one hold policy
(`DELETE …/{case}/legalHolds/{hold}`, no body), creating a review set
(`POST …/{case}/reviewSets`), adding a search's results to one
(`POST …/{case}/reviewSets/{set}/addToReviewSet`) and exporting one
(`POST …/{case}/reviewSets/{set}/export`). No `PATCH` or `PUT` exists
anywhere in the crate, and the one `DELETE` is the release of a hold policy. No
route touches custodians or non-custodial data sources, and no route changes a
hold's query or description or removes a single hold source. The only Graph
method that can send a write (`GraphClient::send_write`) takes an approved
plan, and only the approval step can make one; it chooses the method from the
route's own match, never from text. A test (`tests/write_allow_list.rs`) fails
the build if `PATCH` or `PUT` appears anywhere in the crate, if `DELETE`
appears anywhere but the production code of `src/routes.rs` (at most twice), if
an HTTP POST is built anywhere outside `GraphClient::send_write` and the
identity platform's token and device-code client (`src/auth.rs`), or if the
release's call is made anywhere but once in `GraphClient::send_write`.
`hold create`, `hold source add` and `hold release` follow the rules in
"Holds" below; the site route designed for phase 8 would change this rule
again.

Under JavaScript Object Notation (JSON) output (`--json`), exit 0 prints
`{"results": {"applied", "plan", "result"}, "count": 1}`, with `applied` false
and `result` null after a dry run, and exit 3 prints `{"plan", "applied":
false, "error": {"code", "status", "message"}}` whatever `--results-only` says.
In a table, a dry run prints the plan on standard output; exit 3 puts the plan
and the reason on standard error.

## What each write changes

| Command | What it changes |
|---|---|
| `case create` | A new case, visible to eDiscovery administrators. No custodians, data sources or holds. |
| `case close` | The case's status to `closed` (possibly through `closing`, though one observed close read as `closed` within seconds without showing `closing`; Observed). Changes no hold, custodian or data source, since a case with any is refused. The tool never reopens a case; reopening is done by hand in the Purview portal. |
| `search create` | A search over every tenant mailbox in an active case, or with `--person` or `--team` over named people's or teams' mailboxes, people's OneDrives with `--with-onedrive`, and `--site` sites, added as the search's additional sources. Nothing runs until an estimate, report or export is started. No custodians, non-custodial data sources or holds. |
| `search source add` | One additional source of a search's intended list that is missing. Runs nothing and places no hold. |
| `hold create` | A hold policy in an active case, and each named source added to it: people's mailboxes, with `--with-onedrive` their OneDrives, teams' group mailboxes, and `--site` sites. Without a query it keeps all content in those sources, including items users delete, until it is released; with one it keeps what the query matches, and Microsoft clears the rest every seven to fourteen days. The tool releases it only with `hold release`, and cannot change its query or remove a single source; the Purview portal can. |
| `hold source add` | One source of a hold's intended list (a mailbox, a OneDrive, a team's group mailbox or a site) that is missing, added to that hold. |
| `hold release` | Deletes one hold policy, which releases every mailbox and site in it. Other holds and retention policies on those locations are not changed. Content they no longer keep may then be permanently deleted, and the tool cannot undo the release. |
| `estimate` | Runs a search over every tenant mailbox, or over its named sources, adding an estimate operation and its report file to the case. Reads no item content and places no hold. |
| `report` | Runs a search over every tenant mailbox, or over its named sources, adding an item report operation and its zip to the case: one row of metadata (sender, recipients, subject, dates, location) per copy of each item found. Collects no message bodies or attachments and places no hold. |
| `review-set create` | A new, empty review set in an active case, which cannot be deleted from it (Docs). |
| `review-set add` | Copies a search's results into a review set of an active case, adding an operation and its report files to the case. Items cannot be removed from a review set (Docs). Changes no mailbox and places no hold. |
| `review-set export` | Adds an export operation to the case that collects a copy of what a review set holds, with its content, into export packages. The command downloads the export's report files only. Changes no mailbox, places no hold and changes nothing in the review set. |
| `export create` | Runs a search over every tenant mailbox, or over its named sources, adding an export operation to the case that collects a copy of every item found, with its body and attachments, as `.msg` files, and the item report beside them. The command downloads the report part into the data directory, then the items parts if the export is within the item limit its plan states. Changes no mailbox and places no hold. |

### `case create`

- `naming.marker` must not be blank.
- The name is `naming.case_name` rendered with `--topic` (by default
  `Records research - {topic} {yyyy_mm}`), or `--name`. The description is
  `naming.case_description` rendered with `--requester` (which fills
  `{requester}` and defaults to the signed-in account), or `--description`;
  `naming.marker` is added to it when it does not hold the marker already, so
  that a later `case close` can tell the case was made by `purview`.
- Preflight lists every case, to the last page. If any case has the name,
  whatever its status, nothing is sent and the command fails with
  `CaseNameInUse`, listing each match's id and status but not the name.
  Two cases with one name would make every later lookup by name
  ambiguous. A list that stops before its last page refuses too, and so
  does an entry whose name cannot be read.
- `--reuse-existing`: if exactly one case has the name and it is active,
  the command shows it and exits 0 without sending anything
  (`"reused": true`, `"applied": false`). A closed or closing match, or
  several matches, are still refused.

### `case close`

- The case must be active, and must carry `naming.marker` in its
  description or have been created by the signed-in account, unless
  `--any-case` is given; a case allowed by `--any-case` alone gets a
  warning in the plan. Case records in
  the observed tenant carry no `createdBy`, so the marker is what shows a
  case is the tool's.
- Preflight reads the case's custodians, non-custodial data sources and
  legal holds, each to its last page. Any entry refuses with
  `CaseHasHolds`, giving the counts but no name, and the `hold release`
  command for each hold by its id (at most ten). A read that is denied,
  malformed or stops before its last page refuses with
  `ClosePrecheckFailed`, as does a case that is not active.
- After approval, and before the POST, the case and the three lists are
  read again, because holds may have been added while the person answered.
- The POST has no body. `--wait` reads the case until it is `closed`; at
  the deadline (default 15 minutes) or on Ctrl-C the command prints the
  last status and `purview case get <case>`, and exits 5 or 130.

### `search create`

- The query is built from the query flags, or taken from `--kql`, and the
  guard below checks it before sign-in. A query that is not narrowed is
  refused with `GenericQuery` unless `--allow-generic` gives a `--reason`;
  the reason is then recorded in the search's description, and the plan
  carries a warning. A query outside the grammar (`KqlNotUnderstood`) is
  refused with or without the override.
- Preflight reads the case, which must be the case asked for and active
  (`CaseNotActive` otherwise), and lists its searches to the last page. A
  search with the same name, or one whose name cannot be read, refuses
  (`SearchNameInUse` for the first).
- The body's `dataSourceScopes` is always `allTenantMailboxes`: the request
  type has no other value and no field for custodians or other sources.
- The description is `naming.search_description` (by default the query,
  cut at a space and ended with ` …` past 200 characters, then the marker),
  or `--description`, with the marker added as for a case.
- The plan warns when the query has no end date, because an estimate,
  report or export run later also finds items sent after today.
- When the query can match Teams messages, the plan (like those of `estimate`,
  `report` and `export create`) warns about Teams channel coverage (below) and
  about Microsoft 365 Copilot conversations (`IPM.SkypeTeams.Message.Copilot.*`),
  which a Teams search also finds (Observed): local readers leave them out
  unless `--include-copilot` is given, but an export still downloads them.
  A query built with `--exclude-copilot` asks Purview to leave them out by item
  class; that is documented and not yet Observed to take effect (#34), so its
  plan says what the query asks for and how to check, never that they are left
  out, and still says to treat an export as downloading them.
- On a search with `--person`, the plan warns when a word or phrase of
  the query, under no `NOT` and without a wildcard, is a person's own
  name in the directory (display name, given name, surname, or the two
  together, ignoring case), because a search of a mailbox for its owner's
  name finds nearly every item in it (Observed), and suggests splitting it
  into two searches. The warning names `--term #N` or `--kql` and
  `--person #N`, never the term or the name.
- After a 201, the echoed `contentQuery` and `dataSourceScopes` are
  compared with what was sent; a difference is a warning on standard
  error. Check the search with `purview search get` before running an
  action on it.

#### Named sources: `--person`, `--team`, `--with-onedrive` and `--site`

Graph refuses a search create with `dataSourceScopes: "none"`, even with
`additionalSources` inline (Observed). So a named search is still created with
`dataSourceScopes: "allTenantMailboxes"`, and each source is added afterwards
with one `POST …/additionalSources` (Observed). A mailbox source replaces the
search of every mailbox, while a site source adds to it (Derived from
observed hit counts), and `dataSourceScopes` reads `allTenantMailboxes`
either way (Observed). So:

- A named search needs a person or a team. OneDrives require a person.
- `--team` looks up a Microsoft 365 group by id or mail, requires the Team
  provisioning option (Docs) and adds its group mailbox as a mailbox-only user
  source (Observed, `docs/api-notes.md`). A search over every mailbox does not
  find posts in standard Teams channels (Derived from a field test,
  `docs/api-notes.md`), and in field checks it also missed a shared-channel
  post and a new private-channel post, returning an older private-channel post
  only from some people's mailboxes (Observed). Channel posts are searched in
  the group mailboxes of named teams (for a shared channel, the team that hosts
  it), and chats only in the mailboxes of named people, which may also hold
  copies of older private-channel posts (Derived). In field checks,
  private-channel posts and a shared-channel post were each found through the
  group mailbox of the team that hosts the channel; an older private-channel
  post was also returned from some people's mailboxes, and a new one from none
  (Observed, `docs/api-notes.md`).
- Each `--person` is looked up in the directory by `mail`, then as a
  sign-in name (`User.Read.All`, see `docs/auth.md`), and added by the
  user's `mail` as a mailbox only (`includedSources: mailbox`). With
  `--with-onedrive`, the user's OneDrive URL is read from the directory
  (`mySite`) and added as a site; it is never typed. A person not found,
  matching more than one user, without a OneDrive under
  `--with-onedrive`, or the same user as another `--person`, and a site
  that repeats another or is a looked-up OneDrive, are refused with
  `SourceRefused` before anything is sent. The refusal names the flag and
  its position (`--person #2`), never the address.
- The intended list (each source's kind, the person's object id and mail,
  or the URL) is written into the search's description between
  `[[purview-sources v1:` and `]]`. A description that holds that marker
  anywhere else is refused.
- **One approval covers the series.** The plan lists the create and every
  source request, in send order (people's mailboxes, then teams, then
  OneDrives, then sites); its digest covers them all, and JSON `plan.requests`
  lists them. The source requests' path holds `{search}` until the create
  answers; only a search id read from that answer can fill it. Each request is
  sent once.
- **Stopping part way.** A create whose answer has no search id sends no
  source. A source request that Graph refuses, that has an unclear outcome
  or that cannot get a token stops the series. The command then reads the
  search's sources back and exits 4 with `SourcesIncomplete`: `sourceOutcomes`
  gives each intended source as `sent`, `refused`, `unclear` or `not sent`,
  and `present`, `absent` or `unread`. Until its first mailbox source lands
  the search covers every mailbox, and the action preflight refuses it until
  its sources equal the list.
- A source cannot be removed from a search: Graph v1.0 documents listing and
  adding a search's additional sources, and removing only custodian and
  non-custodial sources (Docs). A wrong source means a new search.

`search source add <case> <search>` adds one source of the list that a
complete read shows missing, under its own approval: `--person` for the
mailbox, `--team` for a team's group mailbox, `--person --onedrive` for the
OneDrive, or `--site`. A source not in the list, or present already, and a
person whose mail address in the directory is no longer the one the list
holds, are refused (`SourceRefused`); a search with no list, or a malformed
one, is refused (`SourcesUnverified`). After approval the list and the
source's absence are read again (`SearchChanged`). Graph's message about a
refused source is not shown, because it can quote the address or URL. Graph
refused a duplicate user source per source type (Observed), so sending a
source the read shows absent is safe. Graph also refused a duplicate site
source, with and without a trailing slash (Observed, `docs/api-notes.md`);
a duplicate OneDrive source is not yet observed.

### Actions on a search: `estimate`, `report` and `export create`

Every action runs these checks before its plan, on whatever search it is
given, whoever created it:

- The search is named by id, or by an exact name that only one search in
  the case has, and is read by its id.
- Its `dataSourceScopes` must be exactly `allTenantMailboxes`. Absent, the
  action is refused with `ScopeUnverified`; any other value with
  `ScopeNotAllowed`. There is no override.
- Its custodian and non-custodial source lists must each be empty, read to
  the last page. An entry refuses with `SearchHasSources`; a list that
  cannot be read refuses with `ScopeUnverified`.
- Its additional sources, read to the last page, decide which of two shapes
  it has; anything else is refused:
  - **Tenant-wide:** no additional sources and no intended list in the
    description. Sources without a list refuse with `SearchHasSources`.
  - **Named:** exactly one well-formed intended list naming at least one
    mailbox, and additional sources equal to it: each mailbox a user source
    with the listed object id and mail and `includedSources` exactly
    `mailbox`, each OneDrive or site a site source with the listed URL, none
    missing, none extra, and each with a `holdStatus` of `0` or `notApplied`
    (a missing one fails). A description Graph did not return refuses too. A
    list with no sources (they never landed), a malformed or site-only list,
    or any difference refuses with `SourcesUnverified`. The plan names every
    source and says the action runs over them, not over every mailbox.
- Its current query goes through the guard below. A query outside the
  grammar is always refused; one that is not narrowed is refused unless
  `--allow-generic` gives a `--reason`, which the plan shows. A report
  or export sends the reason as its `description`; an estimate has no description
  to record it in.
- An estimate of the case (for `estimate`), or an item report or export
  (for `report` and `export create`), that is not known to be finished may be a
  duplicate: the operation list does not say which search an operation
  runs, and an entry whose action or status cannot be read counts too. The
  plan names each one, and the action is refused with `ConcurrentOperation`
  unless `--allow-concurrent` is given; `--yes` alone is not enough. A dry run
  shows the plan either way. `--after-running` waits instead: the command
  lists the case's operations until none of that kind is unfinished, reads the
  search again, and only then shows the plan and asks, so the plan is of the
  case as it is when the request is sent. A `--yes` given with it approves
  that plan. A dry run does not wait, and `--after-running` conflicts with
  `--no-wait` and `--allow-concurrent`. At the `--wait-timeout` deadline it
  exits 5, and on Ctrl-C 130, with nothing sent.

The `estimate` plan also warns when the search's query ORs several terms or
groups of terms, giving their count: an estimate returns one total for the
whole query and no count for each alternative, so which term brings the hits
cannot be read from it (Observed). Test a doubtful alternative with an
estimate of a search whose query keeps the rest and holds that alternative
alone.

After approval, and before anything is sent, the search is read again
with the same checks, and nothing is sent if it no longer passes them
(with the check's own error, such as `ScopeNotAllowed`,
`SearchHasSources` or `SourcesUnverified`) or if its query, the guard's
verdict or its named sources differ from the plan (`SearchChanged`). Without
`--allow-concurrent`, the case's operations are listed again too, so an
estimate (for `estimate`), or an item report or export (for `report`
and `export create`), that someone else started while the prompt was open is
refused as a possible duplicate. A change made after these reads is still
possible. The action is then sent once. Its answer must be a 202 naming the
new operation in the `Location` header, on the Graph origin and for the case
posted to, and the operation must be of the action sent (an estimate, an item
report or an export); anything else stops the command with
`UnexpectedLocation` before any download, and the operation may still be
running (`purview operation list <case> --action estimate`, or `--action
report --resolve` or `--action export --resolve`, shows it). The command then
waits for the operation, downloads its report zip and reads it:

- `collection` is `complete` when no location failed, `incomplete` when
  `Locations-*.csv` has a `Status=Failed` row or, for an estimate,
  `Statistics-*.csv` a `StatType=Error` row, and `unchecked` when the zip was
  not read (`--no-download`), a file or a column it needs is missing, a row
  has no location, status or `StatType`, or the zip holds two Locations or
  Statistics files. Failures found are listed either way.
- An estimate can succeed while locations failed (Observed), and a report
  is taken to do the same (Assumption); the command warns, and `--strict`
  makes it exit 4 (`FailedLocations`, or `EvidenceMissing` when the collection
  is unchecked).
- On a named search, `estimate` compares the downloaded `Locations-*.csv` with
  the intended list and warns if the counts of `Site` or `OneDriveSite`
  locations differ, or if no mailbox location appears where the list holds one
  (Observed: a named mailbox with no hits was still listed).
- `estimate` checks the counts against the limits under `volume` in
  `config.json`:
  - `warn_hits` (positive whole number, default 5,000): estimated items;
  - `warn_hits_per_location` (positive whole number, default 1,000): hits in
    one location;
  - `warn_location_share` (whole number from 1 to 100, percent, default 50)
    and `warn_location_share_min_hits` (positive whole number, default 100):
    one location holding more than that share of the hits of two or more
    locations once they total at least the floor (`result.volume.over` names
    the location; the stderr line does not). On a search over named sources
    the hits are summed by source first (a mailbox's primary, archive and
    system locations together), and a search over one source, or one
    person and their OneDrive, skips the check. By source the largest must
    also hold more than halfway between an even split and every hit (75% of
    two sources, 66.7% of three; Assumption), because each person in a chat
    holds a copy of every message in it (Observed, in field use);
  - `max_export_size` (size string such as `10GiB`, default `10GiB`):
    `indexedItemsSize`, unscaled, since `estimate` does not know the export
    settings.

  `size_factor_teams_context` (a number from 1 to 100 with at most three
  decimal places, default 4) is read
  by `report` and `export create` alone, below; a bad value stops neither
  `estimate` nor any other command.

  Each limit passed produces a `warning: VOLUME:` line on stderr and an entry
  in `result.volume.over`. A count that is missing or unreadable leaves its
  limit in `result.volume.unchecked`. Hits per location and location share are
  checked in full only when the estimate `succeeded`, `collection` is
  `complete` and every location has a count; otherwise both are checked on the
  counts present, are still warned about (with `allCounted: false` on a share
  entry), and are listed in `result.volume.unchecked` (the share only where
  it is checked: not on a search over one source). An estimate whose
  status is neither `succeeded` nor `partiallySucceeded` lists every limit it checks in
  `result.volume.unchecked`, with no warning. Volume warnings do not change
  the exit code: they are there so that a person narrows the query or confirms
  the scope before a report or export. With Teams context on, two exports held
  about 4 and 52 times the estimated count (Observed, two runs), so an export
  can be many times larger than the estimate's size.
- At the wait deadline it exits 5, and on Ctrl-C (during the wait or the
  download) 130, with the command that resumes: `operation get --wait
  --check`, or `operation get --check` when Ctrl-C stopped the download of
  a finished operation. The check fetches only the evidence file of the
  operation's own action, and nothing when its detail is not that of its
  action; it never fetches an `Items.*.zip` part. It is never `download`.
  `--wait-timeout` covers the wait; the download has its own timeouts.

`report` also compares the search's latest estimate with
`volume.max_export_size` in `config.json` (default `10GiB`) before its plan,
read from the search's `lastEstimateStatisticsOperation` (Observed). With
Teams context on and a query that can match Teams items, the estimate's
`indexedItemsSize` is first multiplied by
`volume.size_factor_teams_context` (default 4; Assumption: one export with
Teams context on held about four times its estimated item count, Observed,
and the factor uses that count ratio for size). The plan's preflight line shows the size, the factor and
the scaled size. The factor is 1 without Teams context, and with Teams
context on a query that cannot match Teams items, for which the plan already
says Teams context adds nothing; the preflight line then says the query
cannot match Teams items. No factor exists for
the files that `--cloud-attachments` asks for. It refuses with
`TooLarge` when the scaled size is above the limit, and with `VolumeUnchecked` when no size can be compared: Graph has no
estimate of the search or answers with no operation, the latest one is not
finished or did not succeed, it only partly succeeded and its size is within
the limit (a partial size is a lower bound), the search was changed after it
ran, or a time or the size is missing. `--allow-large` with `--reason`
overrides both, and the plan then warns `VOLUME:`; the reason goes into the
report's `description` with any `--allow-generic` one, since one `--reason`
serves both. `--allow-concurrent` does not cover the size, and no flag covers
a token that cannot be refreshed. Only `volume.max_export_size` and
`volume.size_factor_teams_context` are read for a report. A dry run shows the plan either way. The latest estimate is read
again after approval and must be the one the plan showed (`SearchChanged`).
The report's default display name comes from `naming.export_name` (default
`{action} {utc_date} {utc_hhmm}Z`). The estimate can undercount what a report
collects: one tenant's reports held about 10 to 37 rows per estimated item
with Teams context on (Observed), and the plan says so with the estimate's
count. Without Teams context the one report observed held one row per
estimated item (Observed), and that plan says so instead. Both `report` and
`export create` plans also warn to download the files within about two weeks,
because the download service has refused older item report and export files
with HTTP 400 in field use (Observed; the cut-off is Derived).

A report and an export need a Teams context choice on every run: exactly one
of `--teams-context`, which asks for the messages around each Teams hit
(`additionalOptions: teamsAndYammerConversations`, Observed), and
`--no-teams-context`, which leaves them out. No flag, or both, is refused
before sign-in; `defaults.teams_context` in `config.json` no longer decides.
When the search cannot match Teams items, the plan says the choice is expected
to add no Teams context.

For `--no-teams-context`, Graph accepted `exportReport` without
`additionalOptions`: the report held one row per estimated item, as many mail
rows as with Teams context on and about a fifth of the Teams rows, and its
Settings file showed contextual conversations off (Observed, one run). An item
report zip has no Statistics file (Observed), so its `collection` comes from
`Locations-*.csv` alone.

A stopped report resumes with `operation get <case> <op> --wait --check`
(or `--check` alone after Ctrl-C during the download), never `download`, which
would fetch an export's item content if the `Location` header had named one.

`export create` runs every check of `report`, the size limit included,
and posts `exportResult` with `exportFormat: msg` and `additionalOptions:
teamsAndYammerConversations,includeReport` (Observed);
`--no-teams-context` sends `includeReport` alone, and its report held
about one row per estimated item in field use (Observed). The plan warns that an export can hold many times the items
the estimate counts (about 4 and 52 times in two runs with Teams context
on, Observed) and that the download is large and holds message content.

Approval is given on the estimate, so the command downloads the
`Reports-…zip` part first, into the data directory unless `--out` is
given (a directory it creates is mode 0700; an existing one keeps its
mode). It counts the rows of the report's items files and sums the
`Items.*.zip` parts' sizes, prints both on stderr, and downloads the
items parts only within the limit the plan states: `--max-items N`, else
`volume.export_items_per_estimated_item` (positive whole number, default 10)
times the latest estimate's item count, and `--max-size SIZE` when given. With
no estimated count and no `--max-items`, or a report part it cannot count, it
downloads no items part. Past the limit it exits 4 with `ItemsNotDownloaded`,
and the message names `purview download <case> <op>`, to run once the
requester agrees. A stopped export resumes with `operation get --wait
--check`, which prints the same counts on stderr before any items part is
fetched, and then `download`, which checks no limit, so the counts go to the
requester first.

The stderr line and `result.items` also give the unique items
(`uniqueItems`): every report part's rows keyed as `parse items` keys them,
Copilot conversations left out (`uniqueExcludesCopilot`; `copilotItems`
counts the rows left out). `uniqueHashKeyed` counts the items keyed by a
hash of their fields, for rows with no Internet message ID or Immutable ID;
when it is above zero the stderr line says the count is approximate. When that count cannot be completed it is `null`
with `uniqueItemsReason`, never a partial number. The items limit still
counts rows, not unique items: a row is one item in the items parts, so rows
measure what is downloaded, and several mailbox copies of one item are
several rows. A unique count that fails (more than 2,000,000 unique items)
does not change the limit's decision, and neither does a report part with no
`Item class` column, which leaves `uniqueItems` `null` because Copilot rows
cannot be told apart. Once every file the operation lists is named and downloaded,
`result.size` records the total bytes of every downloaded file except
the report parts (`downloadedSize`), beside the estimate's size, the
factor the plan used and the ratio, and a `notice:` line says the same, so
that the size factor can be tuned.

The command reads only the `Reports-…zip` part's Locations file for
`collection`. The download checks each zip's central directory, but no
entry of an `Items.*.zip` part is read, and item content is never
printed. Closing the case does not remove the files: `case close` names
the case's folder in the data directory on stderr, says whether it holds
an items part, and gives a `trash` command for it (on Windows, it says
to delete the folder in File Explorer). Remove the folder when
the work is done.

`export create --format pst` asks Graph for the mail as `.pst` files in
`PSTs.*` parts; the default, `--format msg`, sends the body as before. A
live check found one report row for each exported item, so the item and size
limits apply to a PST export as to a `.msg` one. The plan says that
`export index` lists what PST parts hold, `export read` reads it and
`export attachment` writes an attachment out, and that `case close` counts a `PSTs.*` part as message content.

`export create --include-partially-indexed` sends `exportCriteria:
searchHits,partiallyIndexed`, and `--advanced-indexing`, valid only with it,
adds `advancedIndexing` to `additionalOptions`; without them the body is
unchanged. With the flag the size limit compares the latest estimate's
`indexedItemsSize` plus `unindexedItemsSize`, before the plan and again
after approval, and an estimate without `unindexedItemsSize` refuses with
`VolumeUnchecked` unless `--allow-large`. So does an estimate that gives 0
without having been asked to count these items, as the tool's own estimates
do (`TooLarge` when the indexed items alone pass the limit). These items need not match the query or its dates, and the plan says
so: in a live check without `--advanced-indexing` the export held many from
outside the query's dates (Observed). The default item limit counts indexed items only, so the plan warns that
it may be low and names `--max-items`. After an export that succeeded, in full or in part, and
before any file is fetched, the operation must echo the criteria and location
sent, compared as sets that keep every member; otherwise the command exits 1
with `UnexpectedLocation` and downloads nothing. An export that did not
succeed keeps its own failure and downloads its report part only, since its
options were not checked. Graph is documented to read `includeReport` and `advancedIndexing`
back as `unknownFutureValue` without a `Prefer` header the tool does not send.
`includeReport` alone read back that way, or left out as the tool's own
hand-written fixture shows it, is unambiguous and accepted. In a live check
Graph gave every value by name. With `--advanced-indexing` both collapse to one
`unknownFutureValue` or are both left out, which cannot show whether advanced
indexing ran (`optionsEcho: unverified`), and any other
difference in `additionalOptions` is `optionsEcho: mismatch`: in both cases
the command downloads the report part only and exits 4 with
`ItemsNotDownloaded` and the `download` command, under `--no-download` too
when the export lists parts beyond the report. The plan warns of this under
`--advanced-indexing`. A `--no-wait`, deadline or Ctrl-C document carries
what was sent under `sent`, and `operation get` on such an export shows
`optionsEcho` (`read` or `unverified`) from the record alone.

`export create --html-transcripts`, `--cloud-attachments`, `--folder-paths`,
`--condense-paths`, `--friendly-names` and `--split-by-location` each add one
value to `additionalOptions`. In a live check of all six together, of all but
`--cloud-attachments`, and of that one alone, with `--format msg`, every
exported item had one report row, so the same limits apply. The operation must
echo what was sent as under `--include-partially-indexed`. With `--format pst`
and any of them, which is not yet observed, the export is report-only: its gate
refuses every part beyond the report before it looks at any limit, the command
exits 4 with `ItemsNotDownloaded` and the `download` command for the rest, and
`--max-items` and `--max-size` are refused before sign-in. Linked files are not in Graph's estimate, so
the size limit does not see them; the plan says so under
`--cloud-attachments`. The names that `--friendly-names` asks for can hold
what a sender wrote: every command that reads an export treats entry names as
untrusted, and none uses one as a local file name.

`export index` and `export read` open each `.pst` file in place inside the
zip and write nothing of it to disk. The files are untrusted: every walk, size and
allocation is bounded. A file, a folder or an item's Internet message ID that
cannot be read is counted under a reason that makes the run exit 4
(`PstUnreadable`), never a hang or the end of the run. With `--entry`, `--item`
or `--immutable-id`, `export read` gives a warning instead for the message ID
of an item not asked for. `export index` reads each item's Internet message
ID when there is a `--report`, and no other part of a message. `export read`
reads at most `--max-entry-bytes` of one item (to find its Internet message ID,
at most 64 MiB when that is more), and one that cannot be read has
a record with the error `pstItemUnreadable`. A `.pst` file's name can hold a
mailbox's address, so the summary on stderr names an item with an error by the
file's place in its part. A run that holds more than 2,000,000 items stops
there and exits 4 with `TooManyItems`.

A message attached to an item is read with it, to eight levels, all under the
item's one `--max-entry-bytes`. One that is deeper (`attachedTooDeep`) or
damaged has an `error` of its own and counts the item as one with an error,
so the run exits 4. Damage that is found on opening a `.msg` file refuses the
whole item, its attached messages with it. A link in its body loses its query as in any other.

`export document` refuses a part of a PST export with `PstPart`, from its
entry names and the `manifest.json` beside the zip, when it does
not hold the document named, since a PST export keeps its documents in an
items part. It names no file in the error. A user's own
`.pst` document does not make a part one of a PST export: any file below
`SharePoint/` is a document, and neither a `.pst` nor a report file there
is taken for the export's own.

`export index` and `export read` never leave part of an export out without
saying so. Every entry of the zips given and every row of the report given
is read, listed, left out because a flag asked for that, or counted under a
reason that makes the run exit 4: content that no command reads
(`ContentNotUnderstood`), an item Purview did not export
(`ItemsNotExported`), a message that lists no attachment although the report
says it has one (`AttachmentsMissing`, in `export read`), and a row or an entry
without its other half. Without
`--report` nothing shows whether the export is complete, and both say so.

A Teams transcript, an HTML file, is read as text: nothing in it is run and
nothing it links to is fetched. A person's message can imitate the parts of
the file that Purview writes, such as a reaction, so a finding that rests on
one should be checked in the file itself. Text outside its messages makes the
run exit 4.

`export document` and `export attachment` write every kind of file, with no
refusal by kind (for `export attachment`, the maintainer's decision of 15
December 2026), and mark each file they write as downloaded from elsewhere, as a browser marks
a download, so that the operating system's own checks apply when the file
is opened. On Windows it writes a `Zone.Identifier` alternate data stream
holding `[ZoneTransfer]` and `ZoneId=3`, the Internet zone, which Office
Protected View, macro blocking and SmartScreen read (Assumption). On macOS it
sets the `com.apple.quarantine` extended attribute to
`0081;<hex time>;purview;`, which Gatekeeper and Launch Services read
(Assumption). Linux has no common marker, and nothing is set. A marker that
cannot be set, as on a volume without alternate data streams, is a
warning on standard error and in the result's `originMark`; the file is
kept. `export document` names the file `<32 hex>.<extension>` from the
entry, or `document-<32 hex>`, from the SHA-256 of the entry, when the entry
has a friendly name, which is a person's text and is never used. The
extension is left out when it is not 1 to 16 ASCII letters and digits
(`extensionKept: false`). `export attachment` names it
`<entry stem>-attachment-<index>`, the stem being the entry's 32 digits or,
for a friendly name, `item-` and 32 digits of its SHA-256, or, for an item of
a `.pst` file, whose name can hold a mailbox's address,
`pst-<part number>-<place of the file in the part>-<item>`, never from the attachment's name, with
the extension of a kind recognised from the bytes (an image, a PDF or
plain text, so that script source is written as `.txt`), else the last
extension of the attachment's name under the same rule, with a warning
that it may not match the content, else none (`extensionKept: false`).
The result's `path` can therefore end in an extension the sender chose,
except the fourteen kinds a folder view acts on merely by showing them:
`.lnk`, `.pif`, `.url`, `.website`, `.scf`, `.desktop`, `.webloc`,
`.inetloc`, `.library-ms`, `.searchConnector-ms`, `.search-ms`, `.theme`,
`.themepack` and `.deskthemepack`, compared in any case after trailing
dots and white space are removed. Windows Explorer resolves a `.lnk`'s or
`.pif`'s icon path, or the icon file a `.url`, `.website` or `.scf` names,
on display, and reads the wallpaper and brand image paths of a theme to
draw its thumbnail (Docs: CVE-2024-21320 and CVE-2024-38030); either can
send an authentication attempt to another computer with no click
(Assumption for all but the themes). Finder treats `.webloc` and
`.inetloc` the same way (Assumption), and the origin marker does not stop
it. Both commands write such a file with no extension, its bytes
unchanged, with `extensionKept: false`, `activeKind: true` and a fixed
warning that names the kind only as a shortcut, a theme or a search or
library description. A kind recognised from an
attachment's bytes keeps its extension, so a text `.url` is still written
as `.txt`.
The caution names the kinds that act when a file browser merely shows them
or when they are opened (shortcuts such as `.url`, `.lnk`, `.scf`,
`.library-ms` and `.searchConnector-ms`, scripts and HTML applications
such as `.hta`, `.js`, `.ps1`, `.sh` and `.py`, programs, installers and
disk images such as `.exe`, `.msi` and `.cab`, Office files that can hold
macros, legacy `.doc`, `.xls` and `.ppt` and Access databases among them,
registry and remote desktop files, and web pages, help files, OneNote
files, Office add-ins and web queries such as `.html`, `.svg`, `.chm`,
`.one`, `.xll` and `.iqy`), and `activeKind` with a fixed warning flags a
document entry whose last extension is one of them, or an attachment whose
written extension or own last extension is, or whose declared type is a
program's, installer's, shortcut's, script's or macro-enabled add-in's
(such as `application/x-msdownload`), so that a `.url` whose bytes are
text, written as `.txt`, is still flagged. No warning repeats the
attachment's name, extension or declared type. The list, the marker
and the caution live in `src/export/untrusted_file.rs`, which both
commands share.

`purview operation get <case> <op> --check` runs the same collection
check on an existing operation, downloading its evidence file into the
data directory; a later `download` reuses that file.

### Unclear outcomes

If the POST gets no answer after connecting, times out, gets HTTP 408, 429
or a 5xx, or gets an answer that cannot be read, it is not sent again. (A refused
connection before reaching Graph fails with `CommandFailed`, status 0, with
nothing sent.) On an unclear outcome of a single-request write, a search create
or a hold create:

- `case create` lists the cases with the planned name;
- `search create` lists the case's searches with the planned name;
- `search source add` reads the search's additional sources back and reports
  whether the source is present, absent (noting it may be sent again for a
  user or site source, since Graph refused duplicates, Observed, while a
  duplicate OneDrive source is not yet observed), or unread (`purview search
  get <case> <search>`);
- `hold create` lists the case's holds with the planned name, by name alone,
  since a hold's `createdBy` does not identify the account (Observed);
- `hold source add` reads the hold's source lists once and reports whether the
  mailbox is present, absent, held with other included sources, or unread
  (`purview hold get <case> --hold-id=<id>`);
- `case close` reads the case once and shows its status;
- `estimate` lists the estimates of the case created since just before the
  request by the signed-in account (or with no creator recorded);
- `report` and `export create` list the item reports and exports created the
  same way, reading each of the first 10 on its own to tell a report from an
  export (the list shows both as `exportResult`).

The command then fails with `WriteOutcomeUnknown`, naming each candidate by
id. Entries on pages read before a page failed are still shown, with a note
that the list stopped early. Case and search names are not unique, so a
match is only a candidate. Hold names are unique across the tenant (Observed,
`docs/api-notes.md`, PR 8.0d), so a hold match is the one hold with that
name, though someone else may have made it. Check each candidate with
`purview case get`, `purview search get` or `purview hold get` before
running the command again. Purview may not list a new case, search or
operation at once.

## Holds and review sets, built in part

`hold list`, `hold get`, `review-set list` and `review-set get` (read-only),
`hold create` and `hold source add`, with or without a query, `hold release`, and
`review-set create`, `review-set add` and `review-set export` are built (PR 8.2, PR 8.3,
PR 10.1, PR 10.2 and PR 10.3).
The rules below that name `--site`, `--with-onedrive`, `--onedrive` or `--team` are built
ahead of the live checks PR 8.0b and 8.0c, which run from that build: until they pass,
whether Graph accepts a site or OneDrive as a hold's site source in the form sent, reads it
back with its URL, and accepts a team's group mailbox as a hold's user source is an
Assumption, each such plan says so, and the result exits 4 when a source does not read
present. The tool changes no hold's query or
description and removes no single hold source. Whether Graph needs `Content-Length: 0` on the release, as it did on the close of a
case, has not been checked live; the release sends it. Phase 9's `export create` options are described
above; `--format pst` together with one of the six further options has not been checked live.

### Holds (phase 8)

`hold list` and `hold get` are built and only read: they list a case's hold policies and
show one with its sources, its effective scope and whether the policy reports itself
applied. `hold create` and `hold source add` place a hold on mailboxes, OneDrives and
sites, and `hold release`
deletes one hold policy; all three are built. The tenant's eDiscovery administrators are
trusted, so these commands work on any hold in any active case; the tool does not require
that it created the case or the hold. `naming.marker` in a hold's description is shown for
information only.

The commands that change a hold, `hold source add` and `hold release`, take the hold only
as `--hold-id ID`, which never matches a name, and every command the tool prints names a
hold that way, attached as `--hold-id=<id>`. A hold id never begins with `-`. Only `hold get` also accepts a name, looked up in the case's full hold list.
The hold is then read by its id, and an answer with another id is refused.

**Placing a hold.**

- The case must be active.
- Every person and team is named with `--person` or `--team` and looked up in the
  directory before the plan, as for `search create`; a `--site` URL is checked for its form
  only, and must name a site's root, not a subsite, because Microsoft places a hold on a
  subsite on its parent site instead; a URL outside the allowed form (ASCII letters,
  digits, `-`, `.`, `_` and `~` in the path, no `%`, port, query or fragment) is refused. A refusal names the flag and its position, never the
  address or URL. A hold that names a `--team` must name at least one `--site` too, since
  the team's channel files are in its SharePoint site; the tool does not check that the
  site is the team's, and the plan says so.
- Without query flags the hold keeps all content in its sources. With them (the query
  flags of `search create`, without `--allow-generic`, `--agreed-term`,
  `--exclude-copilot` or `--only-copilot`), it keeps what
  the query matches, and also, by Microsoft's hold guidance, partially indexed items and
  everything in a location where more than five holds apply. `hold source add` takes its
  wording from the hold's own query, as read and checked against the recorded digest. The query is checked by the parser, but the guard's
  generic-query refusal does not apply: a broad hold keeps more, which is the safe
  direction. For a query-based hold the plan says that matching content, including items
  users delete, is kept until the hold is released; that content that does not match is
  cleared every seven to fourteen days, except where more than five holds apply to a
  location, and that partially indexed items are always kept (Microsoft's hold guidance);
  that a query-based hold needs a higher licence tier; and, when the query holds any word,
  phrase or `subject:` (excluded ones included) rather than only dates, addresses or item
  types, that keyword conditions do not apply reliably to encrypted or partially indexed
  items. `itemclass:` is refused in a hold's query, and the two flags that write it are
  not offered, until a search has shown what it does. `NEAR(n=N)` is refused in a hold's
  query too: it has been checked in a search only. A hold with a site or OneDrive
  source (and so any hold with a `--team`) takes only `--term` and `--kql`: the other
  query flags build mail properties, which do not select files, and the plan warns which
  restrictions in a `--kql` query do not apply to files. `date>=` and `date<=` are each
  refused in such a query unless a live check over known documents on both sides of a
  cutoff has shown that operator keeping and excluding the right ones. The query's digest is recorded
  in the hold's list of intended sources. If the create's answer does not echo the query
  unchanged, no source is added and the command exits 4; the final read is checked the
  same way.
- The hold's id is taken from the create's answer. The `Location` header of a hold
  request is never followed: one live check found it naming a host other than Graph's.
  The result reports each source's state from a read after the requests, never from a
  request's answer, which in one live check said `applied` a minute before a read said
  `notApplied`.
- The plan lists every request and every source. For a hold without a query it says that
  all content, including items users delete, is kept until the hold is released; that the hold is listed in the case, on
  each held mailbox and in the tenant's hold reporting; and that it may take up to 24 hours
  to take effect. It warns that each held user needs a licence with eDiscovery hold rights,
  and that a team's group mailbox does not hold the team's files, which are in its
  SharePoint site, or its members' chats and OneDrives. The team's site holds its standard
  channels' files only: each private or shared channel has a SharePoint site of its own,
  held only when named with `--site`.
- The result exits 0 only when every source of the hold list is present (for `hold
  source add`, the others as well as the one it adds) and the hold reads as succeeded
  or still pending: status `Success` or `Pending`, enabled, no errors listed, its sources
  established, and each source applied or being applied, or not yet applied while the
  hold is pending. Anything else exits 4, including a status or source state that is
  missing or unknown, and a source not applied under a hold that reads `Success`. A pending
  hold can take up to 24 hours; the result says so.
- One approval covers the create and every source request. Graph's error text from these
  requests, which can repeat an address, is not shown.
- Approval needs the case name typed at a terminal, for `hold create` and `hold source add`
  alike, or `--yes`. After approval `hold create` reads the case, its hold list and each
  person again before the create: a hold that took the name is `HoldNameInUse`, and an
  inactive case, an unreadable list or a changed directory entry is `HoldChanged`. `--dry-run`, `--expect-digest`, `--no-write` and the read-only refusal
  apply as to every write.
- The hold's own list of intended sources is written into its description, in a form a
  search's list cannot be mistaken for. `hold source add` adds only a source that list holds
  and a complete read shows missing, never one that is present with other included
  sources (a OneDrive held through its owner's mailbox source included), only to a hold that is enabled and whose query is still the
  one its list records, and
  reads the hold and the directory again after approval; a `--site` URL is checked for its
  form only. The tool never adds a source a
  plan did not show, never changes a hold's query or description, and never removes one
  source from a hold.

**Releasing a hold.**

- One hold per run, in an active case.
- Preflight reads the case, the hold and both of its source lists to their last pages, and
  refuses with `HoldPrecheckFailed` when a read fails or the policy's `isEnabled` or
  `displayName` cannot be read. It establishes everything the hold covers: each mailbox's address and included sources (with
  the OneDrive address when it includes one) and each site's URL. If that cannot be
  established, nothing is sent.
- The hold's current query is compared with the one its list of intended sources records.
  A query that differs, or a list that cannot be read, does not stop the release, which is
  the remedy for such a hold, but the plan warns; a hold with no list (one placed in the
  portal) is said to have no recorded intent. The comparison is made again after approval,
  and a different result stops the command with `HoldChanged`.
- The plan shows all of it, with the hold's names, query, errors, addresses and URLs placed
  where `--wrap-untrusted` wraps them. Whenever the case holds another hold, whatever its
  status, the plan warns, in case that hold is meant to replace this one: release the old
  hold only under the release rule that every hold write gives (`RELEASE_ADVICE`): the new
  one was made with `purview hold create` (one made otherwise cannot be verified by the
  tool, and the release is then the case owner's decision on their own checks), reads `effective: true`, its `sourceCheck` is not null, shows every listed source
  present with no other, and its `query` reads `matches` (`null` only for a hold with no
  query; `changed` or `unreadable` fail), it lists every location the old hold should keep,
  and its query keeps at least what the old one kept, which you compare. The warning is
  advice; the tool does not enforce the order.
- The plan warns that once no hold keeps it, content in these locations may be permanently
  deleted by retention policies, by users or by site deletion; that Microsoft describes a
  delay hold of up to 30 days, handled differently for mailboxes and sites, and other holds
  and retention policies can keep content longer; and that the tool cannot undo a release.
- Approval needs the hold's name typed at a terminal. A `--yes`, given as the flag or as
  `PURVIEW_YES=true`, approves only together with a matching `--expect-digest`, at a terminal
  or not. The release digest covers the hold's id, name, description, query and enabled
  state, and each source's kind, id, address or URL and included sources, as read, so a
  hold that changed after the dry run does not match it. The hold's status, its errors and
  each source's hold status are shown but left out, since they change while a hold is
  applied.
- Without `--yes`, and with no terminal to type the name at, nothing is sent and the
  command exits 3 with `ConfirmationRequired`, whose message names `--yes` with
  `--expect-digest` from a dry run.
- After approval the case, the hold and its sources are read again, and a change in those
  same fields stops the command with `HoldChanged`; a read that fails refuses as it does
  before the plan. Graph offers no conditional delete, so a source added
  after this recheck is released too.
- The one request is a `DELETE` of the hold policy, sent once and never again. Graph's
  message about it, which can quote the hold's name, is not shown. Graph documents 204;
  any other success is treated as an unclear outcome. `--wait` reads the hold
  until Graph answers 404, which shows only that the policy no longer reads, not that every
  location has been released; a read with no answer, 429 or a 5xx continues the wait, and
  any other failed read ends it with exit 1, since the state is then unknown. At the
  deadline or on Ctrl-C the message says the policy still read only when the last read
  returned it. An unclear
  outcome reads the hold once, reports it as still present, no longer read, or unknown, and
  fails with `WriteOutcomeUnknown`. Afterwards, only when complete reads show the case with
  no hold, custodian or non-custodial source left does a notice suggest `case close`, which
  still makes its own checks.

**The allow list.** The write allow list gains four routes: three more `POST`s (create
a hold, add a user source to it, add a site source to it) and one `DELETE` (release a
hold), whatever phase 10 has added by then. All four are built (eleven routes from phases
1 to 8, the `DELETE` among them, and fourteen with phase 10's three); the site source is
built ahead of PR 8.0b's live check. `tests/write_allow_list.rs`
allows the word `DELETE` only in the production code of `src/routes.rs`, at most twice,
and one `.delete(` HTTP call only in `GraphClient::send_write`. `PATCH` and `PUT` stay
forbidden everywhere.

**`case close`.** It still refuses a case with any hold, because closing a case turns its
holds off without these checks. Its message names `purview hold release <case-id>
--hold-id=<id>` for each hold, at most ten with the count of the rest, as the command the
release rule governs; a hold whose id cannot be shown is counted and pointed at `purview
hold list`.

### Review sets (phase 10)

Designed in `docs/SPEC.md` section 3.5 ("Review-set commands") and phase 10. The
read-only `review-set list` and `review-set get` (PR 10.1) and the writes `review-set
create` and `review-set add` (PR 10.2) and `review-set export` (PR 10.3) are built.
`review-set create` refuses a case that is not
active and a name a review set of the case already has (`ReviewSetNameInUse`, which
names ids and dates only), adds `naming.marker` to the description, and is approved with
`y` or `--yes`, as `case create` is. `review-set create` adds an empty
review set, which Microsoft says cannot be deleted from its case. `review-set add` copies a
search's results into a review set, which cannot be undone: the search goes through the
same preflight as an export (its scope, its sources and the guard on its current query),
the size check against its latest estimate, and the duplicate check (unless
`--allow-concurrent`), and approval needs the
review set's name typed at a terminal, or `--yes`; with partially indexed items included,
the size compared covers them too, or the command refuses, and the size limit is
overridden only with `--allow-large` and a reason, as the guard's refusal of a generic
query is only with `--allow-generic` and a reason. `review-set export` always needs an active
case, and refuses while an export is already running unless `--allow-concurrent` is
given (which overrides only that refusal). It also refuses while an add to that review
set, or one whose review set cannot be read, has not finished, since the set's content is
still changing; `--after-running` waits for it, and `--allow-concurrent` does not override
it. It reads the review set again after approval, makes both checks again, and
downloads nothing unless the operation Graph names is a review-set export with the
planned name; it then downloads the summary and load files only (the files named
`Reports-…`), until a count is known to compare the content with. Graph does not let an add's review set and search be read back from
its operation (Derived: every way tried failed, Observed), so both commands rely on the operation that
the `Location` header of their own request names. A `Location` header the tool does not
accept, or an operation that is not the one sent, stops either command with exit 1,
nothing downloaded, and the `operation list` command to run: for an add, another action,
another creator than the signed-in account, a creation time before the recheck's window,
other options, or a review set or search that Graph does give and that differs; for an
export, the same, with the output name in place of the options (an export has no
search). A result that could not compare the review set or search says so, with
`relationships: "unread"`. Only an unclear outcome lists candidate operations, shown by
operation id, status and date only, never used; an add's candidates cannot be told
apart by review set or search, and an export's are marked by output name, and by review
set when Graph gives one. Graph's message is dropped when a create or export
request fails or its outcome is unclear, since it could repeat the review set's or the
export's name or description; a refusal (4xx) keeps its code and HTTP status, and an unclear outcome is
`WriteOutcomeUnknown` with a fixed reason. A run stopped while `--after-running` waits has
sent nothing. One stopped after the request and before the operation finished
(`--no-wait`, the deadline or Ctrl-C) says the operation was submitted and not verified,
and `operation get --wait --check` on the operation the request's own `Location` named
checks only that its action and detail agree before any evidence is downloaded; it shows its creator, creation time and options, its review set
and search when Graph gives them, and the output name for an export, for the operator to
compare with what the submitted result says was sent and with the earliest creation
time it gives. One stopped during the download says the
operation was verified, that some files may already be downloaded, and gives
`operation get --check`, which downloads into the default data directory, not into an
`--out` directory the first run was given. `review-set add` reads the search's latest estimate again
after approval and repeats the size check. Review-set names and export names are tenant
text, wrapped by `--wrap-untrusted`. The allow list grew by three `POST`s, and grows by
two more when saved queries and tags are built; no route updates or deletes a review set or a query, and the tool never sends
`purgeData`.

As built, `review-set add` downloads the add's report files (every file Graph lists that
is not an items or PST part) into the data directory, or `--out`, and reads none of
them: its result gives each file's local path under `localPath`, which
`--wrap-untrusted` wraps since the name comes from the tenant, lists a file it could not
download by name and `declaredSize` only, and says `collection: "unchecked"`. The size
Graph gives an add's file is not its length (Observed in field use), so the file is
checked against `Content-Length`, the zip check and the size limits, and Graph's figure
is reported as `declaredSize`. `parse` and `case record` never
take those files for a search's report, because the manifest records them under the
add's action. Its plan lists the review set, the search and each named source in
objects under `output::UNTRUSTED_KEYS`, never in a plain line, and the plan is never
marked as the operator's own text. Graph's message about an add's request is dropped,
as for `review-set create`, since it can quote the review set's or the search's name.

As built, `review-set export` sends `outputName`, a description that holds
`naming.marker`, `exportOptions: originalFiles` and `exportStructure` `msg` or `pst`, and
is approved with `y` or `--yes`. That Graph accepts `originalFiles` alone is an Assumption:
the two exports observed sent `originalFiles,fileInfo` (`docs/api-notes.md`). An unfinished
add blocks the plan with `ReviewSetFilling` unless Graph names another review set for it,
which it does not while an add runs (Observed), so in practice any unfinished add in the
case blocks. An unfinished operation whose action is none that Graph documents counts as
an add and as an export, since neither can be ruled out, and an add with a missing or
unknown status counts as unfinished. The plan lists the case's finished adds by id, status and date, says in fixed
text that neither the total nor the searches added are known, and gives the review set's
name and any other unfinished export's `outputName` in objects under
`output::UNTRUSTED_KEYS`. It downloads only the files named `Reports-…` into the data
directory, or `--out`, and reads none of them: each is listed with its path under
`localPath`, each content part (`Items.*` or `PSTs.*`) by name and size as
`notDownloaded`, and when the export lists a content part the command exits 4 with
`ItemsNotDownloaded` and the `purview download` command that fetches it. `parse` and `case
record` never take an export's report for a search's, because the manifest records it
under the export's action. A stopped run's document gives what was sent under `sent`, the
`outputName` wrapped by `--wrap-untrusted`; the human line names the flag, never the name.

## The guard against generic tenant-wide searches

Without named sources, a search covers every mailbox in the tenant (see Named
sources above for Teams channel coverage). A search on a common word reads a
large amount of unrelated mail and Teams chat messages. The guard checks a
Keyword Query Language (KQL) query and refuses a generic one before anything
is sent:

> Every branch of the query that can match a message must be narrowed. A
> branch is narrowed by a positive specific term, or by a positive
> `participants:` restriction on a full address.

The guard catches mistakes. It is not a security control: anyone with the
Purview eDiscovery role can run the same search in the portal.

`purview kql` runs the guard locally, with no sign-in, and shows its
reasons:

```console
$ purview kql --term orders-api --participant alex@contoso.example
kql: "orders-api" AND participants:alex@contoso.example
COLUMN  FIELD         VALUE                 NEGATED  CLASS      RULE
1       term          "orders-api"                   specific   6: a letter with a digit, or with - _ . / @ : between two characters
18      participants  alex@contoso.example           narrowing  participants: on a full address
verdict: narrowed
```

It exits 0 when the query is narrowed. Otherwise it prints the same report,
then fails with exit 1 and the error code `GenericQuery`, naming the column
of a branch that is not narrowed. A query outside the supported grammar
fails with `KqlNotUnderstood` and the column of the construct; when
several constructs are refused, the one message numbers each with its
column, up to 10 of them. Under
`--json`, a narrowed query prints `{"results": {…}, "count": 1}`; a query
that is not narrowed prints one document holding both
`{"analysis": {…}, "error": {…}}`, with or without `--results-only`.

A narrowed verdict says that the query is not generic. It does not say
that the result is small. When a query can match Teams messages and a
branch of it is held only by two or more `participants:` restrictions, with
no `from:` and no specific text beside them, `purview kql` prints a warning
under its table, and `search create`, `estimate`, `report` and
`export create` put the same warning in their plans: a group chat or a
channel with those participants may match too. What `participants:` and
`from:` match on Teams items has not been observed.

`purview kql` takes no override: it reports what the guard would decide.
`purview search create` accepts `--allow-generic` with a `--reason` that
is not blank, and records the reason in the search description. The
override never accepts a query outside the grammar. `estimate`, `report`
and `export create` take the same override for the search's current query;
`estimate` shows the reason in its plan, and `report` and `export create`
also send it as the report's or export's description.

**A search over named people.** A term that is generic across the tenant
can be specific to a few named people: a surname alone, say. So the rule
that every branch be narrowed does not apply to a search created with `--person` or `--team`,
nor to an action on a search whose sources the preflight has shown to equal
its intended list. Everything else still applies: a query outside the
grammar, or holding a web address, is refused. The plan says the rule did
not apply, and `--allow-generic` is not needed. When the search has OneDrive
or site sources and its query uses `participants:`, `from:`, `to:`, `cc:` or
`bcc:`, the plan warns that the restriction may leave out documents, which
have authors, not participants (Assumption, not yet observed).

**`NEAR`, on a search over named people only.** `a NEAR(n=N) b` matches
items where the two operands are at most `N` words apart. Graph accepted it
in a named search's query, and its estimate counted less than the `AND` of
its operands counted (Observed on one mailbox, `docs/api-notes.md`), so it
matched a subset of it (Derived). How Purview counts the words is not
checked, nor `NEAR` on a search with OneDrive, site or team sources. So the guard reads a `NEAR`
pair as the `AND` of its operands, and accepts it only on a search with
named sources: `search create` with `--person` or `--team`, and an
`estimate`, `report`, `export create` or `review-set add` on a search
whose sources the preflight has shown to equal its intended list. A search
over every mailbox is refused with `NearNeedsNamedSources`, which
`--allow-generic` does not override, and `hold create` refuses it with
`HoldQueryRefused`, because `NEAR` in a hold has not been checked. Each
plan has a line for each pair, naming its operands by column: "NEAR(n=10)
at column 9: this pair matches only items where the operands at columns 1
and 20 are at most 10 words apart". `purview kql` analyses a `NEAR` pair,
prints the same line and says where it is accepted, and lists each pair
under `near` in its JSON, by columns.

### Building a query from flags

`purview kql` and `purview search create` take the same query flags. The groups are ANDed in this order:

| Flag | KQL |
|---|---|
| `--term TEXT` (repeatable) | each quoted, all ORed. A `"`, a `*`, a web address (`http://` or `https://`), or a control or invisible character inside a term is refused |
| `--participant ADDR` (repeatable) | `participants:ADDR`, all ORed. Each must be a full address |
| `--since YYYY-MM-DD` | `sent>=YYYY-MM-DD` |
| `--until YYYY-MM-DD` | `sent<=YYYY-MM-DD` |
| `--kind email\|teams` | `kind:email` or `kind:microsoftteams` |
| `--exclude-from ADDR` (repeatable) | `NOT from:ADDR`, each ANDed |
| `--exclude-copilot` | `NOT itemclass:IPM.SkypeTeams.Message.Copilot*`: asks Purview to leave out Microsoft 365 Copilot conversations (Docs; not yet Observed, #34) |
| `--only-copilot` | `itemclass:IPM.SkypeTeams.Message.Copilot*`: asks for Copilot conversations only (Docs; not yet Observed). Conflicts with `--exclude-copilot` and with `--kind email` |
| `--kql KQL` | raw query; cannot be combined with the eight flags above |
| `--agreed-term TEXT` (repeatable) | no change to the KQL: a phrase the requester agrees is a name counts as specific for this command, and may be given with `--kql`. `kql` shows the resulting classification in its analysis. A write command lists it in its plan, and `search create`, `report` and `export create` also record it in the description they send. A term in `guard.generic_terms` still wins: `kql` classifies it as `generic` under rule 1 (`in guard.generic_terms`), and a write plan says the agreement was overridden |

A group of more than one value is put in parentheses:

```text
("orders-api" OR "orders_export_bucket") AND (participants:alex@contoso.example OR participants:sam@contoso.example) AND sent>=2025-01-01 AND NOT from:noreply@notify.example
```

The built query goes through the same parser as `--kql`, so both forms get
the same verdict.

### Supported grammar

The guard parses the query with a small recursive-descent parser. It
accepts exactly this grammar, in Extended Backus–Naur Form (EBNF), and
refuses everything else:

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

- `AND` binds more tightly than `OR`, and `NOT` applies to the operand that
  follows it. Use parentheses to say anything else.
- `AND`, `OR` and `NOT` must be upper case.
- The unquoted words `and`, `or`, `not`, `near` and `onear`, in any case,
  are refused, because KQL might read them as operators, except the upper
  case `NEAR(n=N)` below. Quote them to search for them.
- `NEAR(n=N)` joins two operands, each a word without `*` or a quoted
  phrase. It is written in upper case with its distance straight after it
  and no spaces: `N` is a whole number from 1 to 50 with no leading zero. A
  pair stands alone: it is the whole query or the whole of a group, so
  `(a NEAR(n=3) b) AND c` and `NOT (a NEAR(n=3) b)` are accepted and
  `a NEAR(n=3) b AND c` and `NOT a NEAR(n=3) b` are refused, because how KQL
  orders `NEAR` against `AND`, `OR` and `NOT` is not checked. A chain such
  as `a NEAR(n=3) b NEAR(n=3) c` is refused. The guard reads a pair as the
  `AND` of its operands. It is accepted only on a search with named sources
  (see "A search over named people" above).
- Two operands with no operator between them are refused. KQL would join
  them with an implicit operator that is easy to misread.
- Refused outright: a prefix `+` or `-`; `ONEAR`, which has not been
  checked against the service; `NEAR` in any form but `NEAR(n=N)`;
  `property:(…)`; ranges with `..`; any property not in the grammar, such
  as `body:`, `recipients:` or `title:`; `=`, `<` and `>`; a wildcard
  anywhere but the end of a word, or in a phrase; a quoted value after an
  address property that is not a full address;
  unbalanced quotes or parentheses; any control character other than tab,
  line feed and carriage return, and any of them inside a phrase; invisible
  characters such as a zero-width space or a bidirectional control, anywhere;
  a web address (`http://` or `https://` in any case, anywhere), which can
  carry a signature in its query: search for its host name or path without
  the scheme;
  and parentheses or `NOT` nested more than 64 deep.
- A digit is any character Unicode counts as numeric, in words and in the
  classifier alike.
- A restriction is written with no space after the `:` or the comparison.
- Tokens are separated by spaces, tabs or line breaks; other Unicode spaces,
  such as a no-break space, are refused outside a phrase. A quote must not
  touch a word or an operator: `"a"AND"b"` is refused.
- Property names are compared ignoring case. Values keep their case.
- `kind:` accepts `email`, `microsoftteams` and `im` in any case.
- `itemclass:` accepts one value, `IPM.SkypeTeams.Message.Copilot*`, in any
  case, unquoted or in quotes: the classes of Microsoft 365 Copilot conversations, as a
  prefix search. Microsoft documents the `ItemClass` property with the syntax
  `itemclass:<class>*`, `NOT property:value`, prefix searches in
  `property:value` and these classes for Copilot (Docs). That the restriction
  leaves Copilot conversations out of a search, or selects them, is not yet
  Observed (#34), so a plan says what the query asks for, never that the
  items are left out. The restriction never narrows a query.
- A `sent` or `date` date must be a real date written as `YYYY-MM-DD`.
- The forms the Purview portal writes are read: `date>=` and `date<=`,
  `kind:im`, and a full address in quotes, such as
  `participants:"alex@contoso.example"`, which reads as the unquoted
  address. `date` is kept as written and is not turned into `sent`: the
  portal writes it for its Date condition, which Microsoft describes as
  covering a document's last-modified date too (Docs); whether `date>=` in
  a query narrows files has not been checked. A `*` inside a phrase, such as
  `"orders api*"`, is refused: write `orders AND api*`. What Purview matches
  for a wildcard inside a phrase has not been checked.

The forms `participants:`, `from:`, `NOT from:`, `sent>=`, `sent<=`,
`kind:email`, `kind:microsoftteams`, quoted phrases and nested parentheses
were accepted at search creation (Observed). `to:`, `cc:`, `bcc:` and
`subject:` are standard KQL (Docs) and have not been observed.

Error messages give the column, counted in characters from 1, and name the
construct. They do not repeat a word or a value from the query, because a
value pasted into the wrong place could be a secret. They quote only the
grammar's fixed symbols, such as `-` or `=`.

### Addresses

Every address in `participants:`, `from:`, `to:`, `cc:` and `bcc:`, and every
`--participant` and `--exclude-from` value, must be a full address:

- it matches
  ``^[A-Za-z0-9][A-Za-z0-9.!#$%&'+/=?^_`{|}~-]*@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$``,
  so the part before `@` starts with a letter or digit;
- it has no `*`;
- the part before `@` is not empty;
- with the query flags it is not quoted; in `--kql`, quotes around the
  whole address are allowed and it is checked without them.

Anything else, including a bare domain such as `contoso.example`, is
refused as a value. Only `participants:` narrows a query.

### Term classification

A phrase, a word or a `subject:` value is split into tokens on whitespace.
Each token is trimmed of leading and trailing `.,;:!?'"()`, then
classified. The first rule that matches wins:

1. The whole text, compared ignoring case:
   - in `guard.generic_terms` → generic (the generic list wins over the
     specific list);
   - in `guard.specific_terms` → specific.
2. A token in the built-in generic list below, compared ignoring case →
   generic.
3. A token shorter than 4 characters → generic.
4. A token of digits only, such as `2025` → generic.
5. A trailing `*`: a stem shorter than 6 characters → generic; otherwise
   the stem is classified by rules 2 to 8. Rules 2 to 4 see the token with
   its `*`, so `a*` is decided by rule 3.
6. A token holding a letter plus a digit, or plus one of `- _ . / @ :` with a letter or
   digit on each side of it (`orders-api`, `export_bucket`, `svc2`; not `retention-`) →
   specific. KQL may read such a separator as a space (Docs), so one at the edge of a word
   is not evidence of a name.
7. A token that is not made of common English words → specific: it is
   taken for a name. The token is split into words at anything that is not
   a letter, an apostrophe or a combining mark (KQL may read such a
   character as a space, Docs). A contraction or possessive loses its
   endings in turn, so `doesn't` is looked up as `does` and `wouldn't've` as
   `would`; an apostrophe left inside splits the word again; a plural in
   `-s` counts as its singular (`KPIs`); and accents, combining marks and
   ligatures (`ﬁ`, `œ`) are folded. Each word is looked up, ignoring case,
   in two bundled lists:
   - the English Speller Database, formerly Spell Checker Oriented Word Lists
     (SCOWL), at its standard size: about 90,000 words of four letters or
     more, with days, months, places, common first names and well-known
     brands (`src/kql/common-words.txt`, made by
     `tests/scripts/common-words.py`; licence in NOTICE);
   - workplace and information technology words that SCOWL writes as two words
     or with a hyphen, such as `onboarding` and `roadmap`
     (`src/kql/workplace-words.txt`, kept by hand).

   `Brindlewick`, `PagerDuty` and `Okta` are specific; `retention`, `Monday`
   and `invoices` are not, in any case. A `*` stem (rule 5) is common when a
   common word starts with it, so `retenti*` is generic.
8. Otherwise → generic.

A phrase is specific if at least one of its tokens is specific. For
example, `"orders-api migration"` is specific; `"2025 contract"`,
`"stock report"` and `"follow-up meeting"` are generic.

Rule 1 compares the whole text, not each token: `guard.specific_terms:
["Slack"]` makes `Slack` specific, but not `"Slack rollout"`.

Rule 1 also takes `--agreed-term TEXT` (repeatable) on `kql`, `search
create`, `estimate`, `report` and `export create`: a phrase or word the
requester agrees is a name, compared with the whole text as the lists
are, for that one command. `guard.generic_terms` still wins over it: such a
term is reported in the plan as not applied, and is not recorded. The
plan lists the agreed terms, and `search create`, `report` and `export
create` record them in the search's or report's description. Nothing is
read back from Purview, so each later action needs its own
`--agreed-term`, shown in its own plan.

#### Built-in generic list

These are common words that rule 6 would otherwise call specific, in
trimmed lower-case form. `src/kql/classify.rs` holds the same list, and a
test asserts that the two are identical.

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

### The verdict

A node is narrowed when every message it can match must also match a
narrowing leaf:

| Node | Narrowed |
|---|---|
| specific phrase or word, `subject:` with a specific value | yes |
| `participants:` with a full address | yes |
| generic phrase or word, `from:`, `to:`, `cc:`, `bcc:`, `kind:`, `itemclass:`, `sent`, `date` | no |
| `NOT x` | no |
| `a AND b AND …` | if any child is narrowed |
| `a NEAR(n=N) b` | as `a AND b` |
| `a OR b OR …` | only if every child is narrowed |
| parentheses | as the inner node |

The query passes if its root is narrowed. For example:

- `"retention" AND participants:alex@contoso.example` passes;
- `NOT "orders-api"`, `kind:email`, `subject:retention` and
  `(participants:alex@contoso.example OR kind:email) AND "retention"` fail.

Only `participants:` narrows, for two reasons. The operating rule this tool
enforces names `participants:`. And how `from:` and `to:` treat Teams
messages has not been observed. To restrict by sender, write
`participants:x AND from:x`.

### Settings

`config.json` in the configuration directory can name terms the
classifier gets wrong:

```json
{
  "guard": {
    "specific_terms": ["Slack", "Apple"],
    "generic_terms": ["pre-approval"]
  }
}
```

Both lists are compared with the whole text of a phrase, word or
`subject:` value, ignoring case. A term in both lists is generic. A missing
list, or `null`, is empty; any other value that is not a list of non-blank
strings is an error.

### Known errors

- A name that is also a common English word, such as `Slack` or `Apple`,
  and a name of two or more common words, such as `"Silver Lantern"`, are
  refused. Agree them for one command with `--agreed-term`, add them to
  `guard.specific_terms`, or search with `--participant`.
- A word that is not on the English list is taken for a name, so an
  ordinary word in another language, such as a French word for invoice,
  passes as specific and is searched for in every mailbox. `purview kql`
  and the `search create` plan name each word that passed only this way
  ("taken as names because they are not common English words"); the plans
  of `estimate`, `report` and `export create`, whose query is the saved
  search's, give their number and list them as `uncommonWords` in the
  preflight, which `--wrap-untrusted` wraps. Check each before
  approving, and add words your organisation uses often to
  `guard.generic_terms`. A word of fewer than four characters, in any
  script, is generic by rule 3.
- Some broad hyphenated or numbered words that are not on the built-in
  list are accepted, such as `pre-approval` or `q3-2025`. Add them to
  `guard.generic_terms`.
- A bare domain or address searched as free text, such as
  `contoso.example`, is specific by rule 6.

The remedies are the settings above and, for the search commands, the
reasoned override.
