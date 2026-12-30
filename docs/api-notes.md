# Microsoft Purview eDiscovery API notes

These notes record how the service behaved when it was called, in public form. They hold
ratios, timings and orders of magnitude, never one tenant's counts, identifiers or names.
Every pull request that depends on a new observation adds to them.

Each entry carries an evidence label, as in `docs/SPEC.md`:

| Label | Meaning |
|---|---|
| **Observed** | Recorded in the maintainer's private API notes of 2026-11-25, from live calls against one tenant |
| **Observed (trace)** | Seen in the raw request and response recordings of the same day, not written into the notes |
| **Prototype** | What the maintainer's private Python prototype does in its source code |
| **Docs** | Microsoft Learn only |
| **Derived** | Inferred from observations |
| **Assumption** | Not checked against the service |

Entries without a date of their own are from 2026-11-25.

## Sign-in and tokens

- An app registration of the user's own, a public client with no secret, gets both tokens
  from one refresh token: a Microsoft Graph token with `eDiscovery.ReadWrite.All`, and a
  token for the Purview eDiscovery app (`b26e684c-5068-4120-a679-64a5d2c909d9`). (Observed)
- The download token was requested with the scope
  `b26e684c-5068-4120-a679-64a5d2c909d9/.default` (Prototype). A download with the resulting
  token succeeded. (Observed)
- The Azure command-line interface's public client cannot get a token for the eDiscovery app:
  the request fails with `AADSTS65002`, because first-party apps need pre-authorisation by
  the API owner, which consent cannot provide. (Observed)
- The Microsoft Graph Command Line Tools client gets a Graph token with
  `eDiscovery.ReadWrite.All` after per-user consent, but `AADSTS65001` for the eDiscovery
  app, so it can search but not download. (Observed)
- The observed consent used the read-write Graph scope set: `eDiscovery.ReadWrite.All
  offline_access openid profile`. (Observed) Whether a session with `eDiscovery.Read.All`
  can list and get is checked in PR 1.4.
- Consent was given per user, as one `oauth2PermissionGrant` per resource with
  `consentType: Principal`: Graph with `eDiscovery.ReadWrite.All offline_access openid
  profile`, and the eDiscovery service principal with `eDiscovery.Download.Read`.
  (Observed) A per-user grant takes a user, not a group. (Docs)
- The observed account held the eDiscovery Administrator role group. (Observed)

## App registration

- The observed tenant had no service principal for the eDiscovery app.
  `az ad sp create --id b26e684c-5068-4120-a679-64a5d2c909d9` created it as
  `MicrosoftPurviewEDiscovery`. It exposes the delegated, admin-consent scope
  `eDiscovery.Download.Read` (`c78f9c7e-bb5c-4125-b69a-5594d2f4ffc2`) and an application
  role of the same name. (Observed)
- The working app had `signInAudience: AzureADMyOrg`, `isFallbackPublicClient: true`, the
  public-client redirect `http://localhost/callback`, no credentials, and in
  `requiredResourceAccess` Graph `eDiscovery.ReadWrite.All`
  (`acb8f680-0834-4146-b69e-4ab1b39745ad`) and the eDiscovery scope above. (Observed)
- A Graph `POST /applications` did not add the caller as an owner. (Observed)
- The app's service principal had `appRoleAssignmentRequired: true`, and users were
  assigned the default role `00000000-0000-0000-0000-000000000000`. (Observed)

## Cases, searches and operations

- Case display names are not unique. (Observed) Some cases were in `closing` status at the
  time of a snapshot; whether they were stuck there is not known. (Observed)
- Creating a case returned 201 with `status: active`. (Observed)
- Closing a case with no holds or custodians returned 204 with an empty body and no
  `Location` header. The case listed as `closed` within seconds, without being seen in
  `closing`. (Observed; on 28 November 2026 a read of the case showed the same, below)
- On a case with none, the custodian, non-custodial data source and legal hold lists each
  answered 200 with an empty `value`, `@odata.count: 0` and no `@odata.nextLink`.
  (Observed, 28 November 2026)
- A `close` POST with an empty body and no `Content-Length` got **411** at once, and the
  case stayed active; the same POST with `Content-Length: 0` got 204. (Observed, 28
  November 2026) A body-less POST therefore needs the header. (Derived)
- Creating a search runs nothing until an action is posted. (Observed) The `contentQuery`
  was echoed unchanged. (Observed)
- Search creation accepted `participants:`, `from:`, `NOT from:`, `sent>=`, `sent<=`,
  `kind:email`, `kind:microsoftteams`, quoted phrases and nested parentheses. (Observed)
- Every action returned 202 with a `Location` header naming the operation. (Observed) The
  header had the key form `…/ediscoverycases('<case>')/operations('<op>')`. (Observed
  (trace))
- Operation ids are 32 hexadecimal characters with no hyphens. (Observed)
- The operation list has base fields only, and shows an `exportReport` operation with
  `action: exportResult`. (Observed) A single GET of the operation carries the typed object
  with counts and files. (Observed)
- A running operation has `completedDateTime` of `0001-01-01T00:00:00Z`. (Observed)
  `percentProgress` was only ever 0 or 100. (Observed (trace))
- An operation can report `succeeded` while some locations failed. (Observed) A tenant-wide
  estimate covered on the order of ten thousand locations, and a handful failed with a
  transient cancellation error. (Observed)
- No 429 was seen. (Observed)

## Timings

From the queries sampled in one tenant (Observed):

- estimates took about 5 minutes, for queries of one to ten terms;
- small item reports took 2 to 4 minutes, and one took 18;
- one large item report took about 50 minutes, most of it queued (Derived from its zip entry
  times);
- one export with its downloads took about 10 minutes.

## Downloads

- The download host was `eur.proxyservice.ediscovery.svc.cloud.microsoft`. (Observed) `eur`
  is read as the tenant's region (Derived); other regions are assumed to share the suffix.
  (Assumption)
- `Authorization: Bearer <download token>` with `X-AllowWithAADToken: true` returned 200. A
  Graph token returned 401. (Observed)
- With redirects disabled, a report download answered 200 directly, with
  `Content-Type: application/octet-stream` and a `Content-Length`. (Observed, PR 1.5) No
  redirect has been seen.
- The `downloadUrl` path ends in `exportaedblobFileResult(<base64 JSON>)`; the JSON holds
  `PackagingJobId`, `CaseId`, `FileName`, `IsDirectDownloadProxy`, `Extension` and
  `FolderType`, and no signature or token. Its only query key is `downloadType`. (Observed,
  PR 1.5)
- Estimate report files had `size: 0` and were well under a megabyte; item report zips had
  their real size. (Observed) An add to a review set's report file had a `size` about 20
  times its length, about the search estimate's indexed size (Observed, PR 10.2, below).
- An export's `exportFileMetadata` listed two files: a `Reports-…zip` in the item report
  layout, on the order of a megabyte, and an `Items.1.001.<export name>.zip`, on the order of
  gigabytes for a few thousand items. (Observed) The `1.001` suggests numbered parts for
  larger exports. (Derived)
- Server file names embed the case, search and export names. (Observed) In the prototype,
  the caller's local time ended up in an export file name. (Observed)

## Report and export contents

- CSV files are UTF-8 with a byte-order mark. (Observed)
- `Summary-*.csv` has no header: key, value and description rows with blank lines between
  groups. Item-report summaries add a help link, `Export Name`, an item count table, an
  "Informational" table and a "Consumption summary". (Observed)
- `Settings-*.csv` has the header `"Setting Name","Value","Description"`, and some rows have
  two fields. (Observed)
- An item report has 162 columns and no body text, with one row per copy of an item in each
  mailbox. A large report held about 37 rows per estimated item and about 12.6 rows per
  unique item. (Observed, one report)
- Two item reports of one search, one with Teams context on and one with
  `--no-teams-context`: the report with context held about 14 times the rows and about 12
  times the unique items of the report without. (Observed, one pair, in field use) This
  compares the two choices; it is not a count of rows per estimated item, which the `report`
  plan quotes.
- A large item report was tens of megabytes compressed and about eleven times larger
  uncompressed, split into items files of about 200 MB each. (Observed)
- `Subject/Title` is empty for Teams messages; `Conversation name` labels them. `Sender`
  is sometimes a Teams thread id. The same person was seen under an old and a new domain.
  (Observed)
- In the three item reports of the PR 2.4 and PR 2.5 live checks, `Workload` was
  `Exchange` on every row, Teams messages included. Teams messages had `Item class`
  `IPM.SkypeTeams.Message` or `IPM.SkypeTeams.SystemMessage`; the other classes seen were
  `IPM.Note`, `IPM.Appointment`, `IPM.Schedule.Meeting.Request`,
  `IPM.Schedule.Meeting.Resp.Pos`, `IPM.AppointmentSnapshot.SkypeTeams.Meeting` and
  `IPM.File.TeamsConversation`. (Observed, PR 3.2)
- The `Sender` of an `IPM.File.TeamsConversation` row can be a list of addresses separated
  by `; `, cut at 255 characters; each of the three reports had at least one. A few `Sender`
  values are a display name with no address. (Observed, PR 3.2)
- With Teams context on, an export held roughly four times the estimated count in one run,
  and about fifty times in another (the field test below). (Observed, two runs)
- An export's report CSV has one row per exported file, and every row had
  `Status: Successful`. `Target path` has the form
  `Items.1.001.<export name>.zip\Exchange\Items\<id>.msg`. Items zips hold one flat folder,
  `Exchange/Items/<32 hex>.msg`, plus two directory entries, and every row matched exactly
  one file. (Observed)
- PR 4.1, one small email-only export (31 items, Teams context on): `export create` with
  `exportFormat: msg` and `additionalOptions: teamsAndYammerConversations,includeReport`
  answered 202 with a `Location` header, and the operation listed two files, a
  `Reports-…StartDirectExport-…zip` of about 14 KB and one `Items.1.001.<export name>.zip`
  of about 4 MB. The single GET showed `action: exportResult`. Both downloads came from the
  proxy host with no redirect. (Observed)
- That items part held 31 entries, all `.msg` and all stored (compression method 0), with no
  directory entries; each had general-purpose flags 0x0808 (a data descriptor and UTF-8
  names). It ended with a Zip64 end record and locator, then the classic end record with a
  zero-length comment, then 296 further bytes, most of them zero. The `zip` crate and the
  tool's own end-record check refused the file until the zip was read as ending at its end
  record. The report part held 4 deflated CSV files, each with a Zip64 extra field, and
  nothing after its end record. No `deflate64` entry was seen. (Observed, one export)
- On that export, PR 4.2's `export index --report` joined all 31 entries, one row each:
  the report's single `Items_0_*.csv` had 162 columns and 31 rows, every `Target path` had
  the form above with the part's server file name, the 32 hexadecimal digits matched the
  entry names exactly, no `Target path` repeated, and every `Status` was `Successful`.
  (Observed, PR 4.2)
- Mail bodies in the exported `.msg` files are often only HTML. `extract-msg` read every item
  except Teams system messages (`IPM.SkypeTeams.SystemMessage`). Quoted reply history
  repeats in every message of a thread. (Observed)

## Not yet observed

1. Whether a missing eDiscovery role gives 403 (not checked in PR 1.4; Assumption).
2. Non-empty custodian and non-custodial source lists. Additional sources were observed
   in PR 7.0.
5. Exports of mail without Teams context (PR 4.1). An item report without it was
   observed in PR 2.5, an export of documents without it in PR 7.0, and an export
   request for Teams items without it was accepted in field use of v0.7.1 (below),
   with no check that each hit came without its neighbours.
6. Case close and hold reads on a case with holds; PR 2.6 checked a case with none.
7. Throttling.
8. The shapes of `failed`, `partiallySucceeded`, `submissionFailed` and `resultInfo`.
9. `Range` support, URL expiry and long downloads (PR 4.1).
10. Zip64 and compression methods in large exports: one small export observed (above); a
    multi-gigabyte one not yet.
11. Numbering of `Items.1.NNN` parts beyond `.001`.
12. Teams message bodies in `.msg` form, and compressed-RTF-only items (PR 5.2).
13. Whether the Summary date format follows locale.
14. Hold reads at scale, and case types beyond Premium (PR 6.1).
15. Case delete: Graph v1.0 documents none, and the tool implements none.

## Live checks

### PR 1.1: device-code sign-in with both tokens stored

Status: **run on 26 November 2026**, with the signed and notarised `v0.1.0-rc.1` build
installed from the Homebrew tap, against a production tenant through a single-tenant
public-client registration whose only assignee was the signing-in account.

- **Sign-in:** the device-code flow succeeded on the first attempt. Login printed
  `downloadReady: true`; no `AADSTS65001` warning appeared.
- **Graph scope returned:** `openid profile email https://graph.microsoft.com/eDiscovery.ReadWrite.All`
  for both the sign-in and each refresh. The sign-in request named `offline_access`, which
  the response omitted, and did not name `email`, which the response added. A refresh token was
  issued all the same. The permission set compared by the tool did not change between
  sign-in and refresh, so the refresh was accepted.
- **Account claims:** the id token carried `preferred_username`, `tid`, `oid` and `name`,
  and no `upn`; login printed `upn: null`.
- **Refresh:** two `auth refresh --json` runs a few seconds apart both succeeded, and both
  `graphExpiresAt` and `downloadExpiresAt` moved later. The download token's lifetime
  differed from the Graph token's.
- **Credential store (macOS):** one generic-password item, service `purview`, account
  `purview:token:<email>`, label `purview — <email>`, description
  `Microsoft Purview eDiscovery token`.
- **Not observed:** the `scope` string of the download-resource response, and whether the
  download redemption returned a new refresh token. The CLI did not report either value,
  and the stored credential was not read.
- **Permissions:** on macOS the local data directory is the configuration directory. The
  per-account lock created `account-locks/` and its parent with mode 0755, and lock files
  0644, before the configuration was first saved; login then warned and narrowed the
  configuration directory to 0700. A later code change creates lock folders 0700 and
  lock files 0600, and refuses a linked lock folder.

### PR 1.2: browser sign-in and the setup script's dry run

Status: **run on 26 November 2026** from a local build of the PR 1.2 branch, signed with a
local code-signing identity, against the same tenant and registration as the PR 1.1 check.

- **Browser sign-in:** `auth login --browser --json` succeeded on the first attempt. The
  registration lists the public-client redirect `http://localhost/callback` without a port;
  the authorization request named `http://localhost:<port>/callback` with the port the
  listener was given, and the identity platform redirected to it. (Observed) Login printed
  `downloadReady: true`.
- **Graph scope returned:** `openid profile email https://graph.microsoft.com/eDiscovery.ReadWrite.All`,
  the same as after device-code sign-in. (Observed)
- **Credential compatibility:** the `v0.1.0-rc.1` release build then ran `auth refresh`
  on the credential the branch build had stored, and it succeeded without a keychain
  prompt. (Observed)
- **Assignment required:** the same sign-in address, opened by the tool in the default
  browser, landed in a profile signed in to a different account, which was not assigned to
  the app. The identity platform refused it with `AADSTS50105` (the user is not assigned to
  the application) before any consent prompt. (Observed)
- **Not observed:** whether the browser reached the listener over IPv4 or IPv6.
- **Setup script, dry run:** `contrib/create-purview-app.sh` without `--apply`, with
  `CLIENT_ID` naming the existing registration and the signed-in account in
  `ASSIGN_USERS`, exited 0 and found the existing owner, service principal, assignment,
  redirect and both per-user grants. Its plan proposed one change: adding `offline_access`,
  `openid` and `profile` to `requiredResourceAccess`, which held only the Graph eDiscovery
  permission and the eDiscovery download scope. (Observed) Reading the registration back
  afterwards showed it unchanged. (Observed)

### PR 1.3: `auth status` through the Graph transport

Status: **run on 26 November 2026** from a local build of the PR 1.3 branch, signed with the
same local code-signing identity as the PR 1.2 check, against the same tenant, registration
and account. The stored Graph token had expired, so the read began with a refresh.

- **Purview role:** `auth status --json --verbose --trace <dir>` exited 0 with
  `purviewRole: ok`; the human form gave the same answer. (Observed) The account holds the
  eDiscovery Administrator role group, so `denied` was not exercised; whether a missing role
  gives 403 is checked in PR 1.4.
- **The read:** `GET /v1.0/security/cases/ediscoveryCases?$top=1` returned 200 with one case
  and no `@odata.nextLink`, in about five seconds (one sample). (Observed) The response
  headers within the trace's kept list were `client-request-id`, `content-type`, `date`,
  `request-id` and `x-ms-ags-diagnostic`; there was no `content-length`. (Observed (trace))
- **Case record fields** in the list: `closedBy`, `closedDateTime`, `createdDateTime`,
  `description`, `displayName`, `externalId`, `id`, `lastModifiedBy`,
  `lastModifiedDateTime` and `status`. (Observed (trace))
- **Graph refresh:** returned scope `openid profile email
  https://graph.microsoft.com/eDiscovery.ReadWrite.All`, as at sign-in, and a new refresh
  token. (Observed)
- **Download redemption** (`auth refresh --verbose`): returned scope
  `b26e684c-5068-4120-a679-64a5d2c909d9/eDiscovery.Download.Read
  b26e684c-5068-4120-a679-64a5d2c909d9/.default`, and a new refresh token, so the download
  redemption rotates the refresh token too. (Observed) This answers the two items PR 1.1
  left unobserved.
- **Trace files:** the trace directory was created 0700 and its file 0600, and neither the
  trace nor stderr held a JSON Web Token or any request header. (Observed)
- **Keychain:** no prompt; the branch build read and updated the item the earlier builds
  wrote. (Observed)

### PR 1.4: read commands

Status: **run on 26 November 2026** from a local build of the PR 1.4 branch, signed with the
same local code-signing identity as the earlier checks, against the same tenant,
registration and account. Every command was a read; the traces stayed outside the
repository.

- **Case records:** the case list returned every case (a few hundred) on one page, with no
  `@odata.nextLink`. List entries and a single case `GET` had the same fields, `closedBy`,
  `closedDateTime`, `createdDateTime`, `description`, `displayName`, `externalId`, `id`,
  `lastModifiedBy`, `lastModifiedDateTime` and `status`, and neither had `createdBy`.
  (Observed) `case list --mine` therefore matches nothing in this tenant and says so, and
  the `CREATED BY` column is empty.
- **Search records:** the search list and a single search `GET` both returned
  `dataSourceScopes` (`allTenantMailboxes` on every search of the case read), with
  `contentQuery`, `createdBy`, `createdDateTime`, `description`, `displayName`, `id`,
  `lastModifiedBy` and `lastModifiedDateTime`. Both also carried `additionalSources` inline,
  with an `@odata.context` annotation of its own, without an `$expand`. (Observed)
- **Source reads:** `GET` on a search's `custodianSources`, `noncustodialSources` and
  `additionalSources` each returned 200 with an empty `value` for a tenant-wide search.
  (Observed) Non-empty lists were not seen.
- **Operations:** the list had base fields only (`action`, `completedDateTime`,
  `createdBy`, `createdDateTime`, `id`, `percentProgress`, `status`) and showed item
  reports and exports alike as `exportResult`; single `GET`s told them apart as
  `exportReport` and `exportResult`, both typed
  `#microsoft.graph.security.ediscoverySearchExportOperation`, and estimates as
  `#microsoft.graph.security.ediscoveryEstimateOperation`. (Observed) An export `GET` also
  carried `cloudAttachmentVersion`, `documentVersion` and `exportSingleItems`, which the
  tool keeps in JSON without reading. (Observed)
- **Download URLs:** the `downloadUrl` of each export file had no query string. (Observed)
  The tool still redacts query values in its output, apart from `downloadType` and the
  OData options `$top`, `$select`, `$filter`, `$expand` and `$skiptoken`.
- **`$expand=search` on operations:** refused on both the list and a single `GET` with HTTP
  400 `BadRequest` ("Could not find a property named 'search'"). (Observed) The tool does
  not send it; an operation's search cannot be read from the operation.
- **Read-only session:** `auth login --read-only` (device code) asked for
  `eDiscovery.Read.All`, and the identity platform returned
  `openid profile email https://graph.microsoft.com/eDiscovery.ReadWrite.All
  https://graph.microsoft.com/eDiscovery.Read.All`: it grants every scope consented for the
  app, so the token is not narrowed. (Observed) `auth status`, `case list`, `case get`,
  `search list`, `search get`, `operation list` and `operation get` all succeeded in that
  session. (Observed) `--read-only` therefore limits what the tool sends, not what the token
  allows; a registration made with `READ_ONLY=1` is the way to narrow the token (Derived). A later
  sign-in without `--read-only` returned both Graph eDiscovery scopes, so the read-only
  sign-in had added a consent for `eDiscovery.Read.All` that persists. (Observed)
- **Missing role:** not checked; whether an account without an eDiscovery role gets 403
  stays an Assumption.

### PR 1.5: download

Status: **run on 27 November 2026** from a local build of the PR 1.5 branch, signed with the
same local code-signing identity as the earlier checks, against the same tenant,
registration and account. The files and traces stayed outside the repository.

- **Estimate report download:** `download` of an existing succeeded estimate read the
  operation, then sent one download `GET`, which answered 200 with no redirect (redirects
  are disabled in the client). (Observed) The file was under a megabyte though Graph gave
  `size: 0`, opened as a zip with `Locations-`, `Settings-`, `Statistics-` and `Summary-`
  CSV files, and was published and recorded. (Observed)
- **Second run:** the same command read the operation, found the file recorded and
  unchanged, and sent no download request and no token request. (Observed)
- **Response headers:** of the headers a trace keeps, the download response had
  `content-length`, `content-type` (`application/octet-stream`) and `date`, and no
  `request-id`. (Observed)

### PR 2.2: `case create` and `search create`

Status: **run on 27 November 2026** from a local build of the PR 2.2 branch (merged into
the PR 2.3 branch), signed with the same local code-signing identity, against the same
tenant and registration, after a new read-write sign-in. The case and search were left open
for PR 2.3. Outputs and traces stayed outside the repository.

- **Sign-in:** a new browser sign-in recorded `access: read-write`; the stored Graph scope
  held both `eDiscovery.Read.All` and `eDiscovery.ReadWrite.All`. (Observed)
- **`case create --dry-run`:** listed every case (a few hundred, one paging chain), found
  none with the name, and printed the plan with no POST. (Observed)
- **`case create --yes`:** one GET of the list, then one POST, answered **201** with the
  case: `status: active`, and the keys `@odata.context`, `closedBy`, `closedDateTime`,
  `createdDateTime`, `description`, `displayName`, `externalId`, `id`, `lastModifiedBy`,
  `lastModifiedDateTime`, `status`. No warning. (Observed)
- **`search create --yes`:** a GET of the case, a GET of its (empty) search list, then one
  POST, answered **201**. The `contentQuery` came back exactly as sent, and
  `dataSourceScopes` as `allTenantMailboxes`. The record's keys were `@odata.context`,
  `contentQuery`, `createdBy`, `createdDateTime`, `dataSourceScopes`, `description`,
  `displayName`, `id`, `lastModifiedBy`, `lastModifiedDateTime`. No warning. (Observed)
- **`createdBy`:** the new search carried `createdBy`; the case record did not. (Observed)

### PR 2.3: `estimate`

Status: **run on 27 November 2026** from a local build of the PR 2.3 branch, on the search
that the PR 2.2 check created (a narrow query: a phrase and one participant). Outputs,
traces and the report zip stayed outside the repository.

- **Preflight:** the search `GET`, then its `custodianSources`, `noncustodialSources` and
  `additionalSources` (each 200, empty) and the case's operations, then the same five
  reads again after approval, then one POST. (Observed)
- **POST:** `estimateStatistics` answered **202** with a `Location` header in the key form
  `https://graph.microsoft.com/v1.0/security/cases/ediscoverycases('<case>')/operations('<op>')`,
  which the parser accepts. (Observed) This settles the check SPEC section 4.4 asks of
  PR 2.3.
- **Wait:** 15 reads of the operation, then `succeeded`. (Observed)
- **Download:** one download `GET` to the regional proxy host, 200, a file of about half a
  megabyte. (Observed)
- **Zip contents:** `Locations-<time>.csv`, `Settings-<time>.csv`, `Statistics-<time>.csv`
  and `Summary-<time>.csv`, each with a byte-order mark. The headers were exactly those
  the parser reads: Locations `DataSourceName,DataSourceType,Location,LocationId,
  LocationType,LocationSubType,Count,Size,Status,ErrorWarning,Query`; Statistics
  `DataSourceName,DataSourceType,Location,LocationType,LocationSubType,StatType,StatName,
  OriginalStatName,Value`; Settings `"Setting Name","Value","Description"`; Summary has no
  header row. (Observed)
- **Locations:** on the order of fourteen thousand rows, one per location and subtype
  (primary mailboxes most, then system and archive mailboxes); Summary's `LocationCount`
  equalled the number of Locations rows. (Observed)
- **Statistics:** for this query, the only rows were `StatType: Error`. (Observed)
- **Collection:** one location failed, in both files, with a message saying the failure
  could be transient; the operation still reported `succeeded`, and the command warned and
  reported `collection: incomplete`. (Observed) This is the case `--strict` exists for.
- **Counts:** the result's `mailboxCount` was a few dozen, with a few hundred indexed items
  and no unindexed items. (Observed) It was first taken to be the number of locations with
  hits. On 29 November 2026 a tenant-wide estimate of a supplier search gave a
  `mailboxCount` about three quarters of the rows with hits in its `Locations-*.csv`
  (Observed), so the two are not the same; what `mailboxCount` counts is not known. The
  estimate result gives `locationsWithHits` apart from it.

### PR 2.4: `report`

Status: **run on 28 November 2026** from a local build of the PR 2.4 branch, on the search
that the PR 2.2 check created and the PR 2.3 check estimated, and on a second, Teams-only
search (`kind:microsoftteams`) created for the check. Outputs, traces and the report zip
stayed outside the repository.

- **Latest estimate:** `GET …/searches/{id}/lastEstimateStatisticsOperation` answered
  **200** with the search's estimate: `action: estimateStatistics`, `status`,
  `createdDateTime`, `completedDateTime`, `createdBy`, `id`, `indexedItemCount`,
  `indexedItemsSize`, `unindexedItemCount`, `unindexedItemsSize`, `mailboxCount`,
  `siteCount`, `percentProgress`, `statisticsOptions` and `reportFileMetadata`, with an
  `@odata.context` and **no `@odata.type`**, unlike a single operation `GET`. (Observed)
  The tool reads the estimate detail of an untyped record by its `action`.
- **Search after an estimate:** the search's `lastModifiedDateTime` still equalled its
  `createdDateTime` a day after its estimate ran and finished, so running an estimate does
  not change it. (Observed) The size limit's rule that an estimate older than the search's
  last change does not count therefore holds.
- **Teams-only estimate:** a search with `kind:microsoftteams` over every tenant mailbox
  estimated with `succeeded` and no hits, on the order of fourteen thousand locations
  searched, two of them failed. (Observed)
- **POST:** `exportReport` with `displayName`, `exportCriteria: searchHits`,
  `exportLocation: responsiveLocations` and `additionalOptions:
  teamsAndYammerConversations` answered **202** with a key-form `Location` header.
  (Observed)
- **Wait:** 12 reads of the operation over about three minutes, then `succeeded`. The
  single `GET` was typed `#microsoft.graph.security.ediscoverySearchExportOperation` with
  `action: exportReport`, `exportFormat: pst`, the `additionalOptions` sent, and
  `description: null`. (Observed)
- **Zip:** one file of about fifty kilobytes holding `Items_0_<time>.csv`,
  `Locations-<time>.csv`, `Settings-<time>.csv` and `Summary-<time>.csv`, and no Statistics
  file. `Items_0` had 162 columns and a few hundred rows. (Observed)
- **Locations:** the same header as an estimate's. It listed a few dozen locations, every
  one `Succeeded`, and fewer than half had a `Count` above zero: an item report's Locations
  file includes locations with no hits. (Observed) `locationsWithHits` counts only rows
  with hits for that reason. The command reported `collection: complete`.
- **Search after a report:** the search's `lastModifiedDateTime` was unchanged. (Observed)

### PR 2.5: `report` without Teams context

Status: **run on 28 November 2026** from a local build of `main` after PR 2.7, signed with the
same local code-signing identity, against the same tenant and registration. The check
created a case and a search with the same query as a search reported with Teams context
on in the PR 2.4 session, estimated it,
ran `report --no-teams-context` and closed the case. Outputs, traces and the report zip
stayed outside the repository.

- **Estimate:** the same item count, indexed size and location count as the PR 2.4
  session's estimate of the same query. One location failed, and the command reported
  `collection: incomplete`. (Observed)
- **POST:** `exportReport` with `displayName`, `exportCriteria: searchHits` and
  `exportLocation: responsiveLocations`, and no `additionalOptions`, answered **202** with
  a key-form `Location` header. (Observed)
- **Wait:** 11 reads of the operation over about two and a half minutes, then
  `succeeded`. The single `GET` showed `action: exportReport`, `exportFormat: pst` and
  `additionalOptions: none`. (Observed)
- **Zip:** the same four files as in PR 2.4. `Items_0` held exactly one row per estimated
  item. The mail rows (`IPM.Note`) were as many as with Teams context on, and the Teams rows
  (`IPM.SkypeTeams.Message`) about a fifth as many; the Teams system messages were gone.
  `Settings` showed `Include contextual Teams and Viva Engage conversations` as `false`
  where PR 2.4's showed `true`. No location failed, and the command reported
  `collection: complete`. (Observed)
- **Rows per item:** with Teams context on, PR 2.4's report of the same query held about
  1.1 rows per estimated item, far below the 10 to 37 of the reports behind the plan's
  row-count warning. (Observed) The rows per item depend on the query, not only on the
  setting. (Derived)
- **Close:** the hold reads answered 200 with empty lists, `POST …/close` answered **204**,
  and the first read afterwards showed `closed`, as in PR 2.6. (Observed)

### PR 2.6: hold reads and case close

Status: **run on 28 November 2026** from a local build of the PR 2.7 branch, signed with the
same local code-signing identity, against the same tenant and registration, on the
acceptance case the tool created in PR 2.2. Outputs and traces stayed outside the
repository.

- **Ownership:** the case record still carried no `createdBy`, so the preflight's ownership
  check was met by `naming.marker` in its description. (Observed) The case is the tool's
  because PR 2.2 created it.
- **Hold reads:** `GET …/custodians`, `…/noncustodialDataSources` and `…/legalHolds` each
  answered **200** with the keys `@odata.context`, `@odata.count` and `value`, an empty
  `value`, `@odata.count: 0` and no `@odata.nextLink`. Each took 3 to 8 seconds. (Observed)
- **First close:** the POST was sent with an empty body and no `Content-Length`. Graph
  answered **411** in milliseconds, with no body, and a read afterwards showed the case
  still `active`. (Observed) The PR 2.7 build was then changed to send `Content-Length: 0`
  and no `Content-Type` when a write has no body.
- **Close:** the same POST with `Content-Length: 0` answered **204** in about 11 seconds,
  with no body and no `Location` header. (Observed)
- **After the close:** the first read of the case, about 5 seconds later, already showed
  `closed`, with `closedDateTime` and `closedBy` set, so any time spent in `closing` was
  shorter than that and was not seen. `closedBy` and
  `lastModifiedBy` named the user by display name only, with no id, and had a null
  `application`. (Observed)
- **Whole run:** about a minute, most of it the case and hold reads made twice: in
  preflight and again after approval. (Observed)

### Field test of v0.5.0 on a supplier case

Status: **run on 29 November 2026** by an agent session with the Homebrew v0.5.0 build, on
a real supplier question: tenant-wide Teams-only searches (`kind:microsoftteams`), three
estimates, one item report without Teams context, one export with it, and the case closed.
Outputs stayed outside the repository and were removed afterwards; only ratios and shapes
are recorded here.

- **Copilot conversations:** the item report of a Teams-only search held, besides
  `IPM.SkypeTeams.Message` rows, rows of the classes
  `IPM.SkypeTeams.Message.Copilot.BizChat`, `.Copilot.WebChat`, `.Copilot.Outlook` and
  `.Copilot.Excel`: a person's prompts to Microsoft 365 Copilot and its answers. They were
  under one in a hundred of the unique items, their `Message kind` column was empty, and
  their `Workload` was `Exchange`. (Observed) Whether a query can leave them out is not
  known: the guard's grammar has no item-class restriction.
- **Report without Teams context:** one row per estimated item again, as in PR 2.5.
  (Observed)
- **Export with Teams context:** about fifty times the estimated count and about sixty times
  its size. One chat gave well over a thousand entries for a single day, so the context
  appears to be whole days of each conversation, not a window around each hit. (Observed:
  counts; Derived: the whole days)
- **Hits in images and files:** items `export read` gave as `noBody` held a screenshot, an
  attached text file or an empty post. The screenshot and the text file held the search
  terms, so the index matches text inside images and attached files. (Observed: contents;
  Derived: the matching)
- **Statistics:** an estimate's Statistics file held only `StatType: Error` rows, with no
  per-term counts, as in PR 2.3. (Observed)
- **Tokens:** a download token that `auth status` showed as expired for about twenty hours
  refreshed with no prompt on first use, and several downloads followed. (Observed) A Graph
  token refreshing during a write was not observed.
- **Download after close:** `download` of the export's parts worked after `case close`, in
  about a minute for half a gigabyte, with no prompt. (Observed)
- **Close of a case holding an export:** `case close --wait` finished in about a minute,
  preflight reads included, and `case get` straight afterwards showed `closed`; whether
  `closing` showed in between was not seen. (Observed)

### PR 7.0: named sources on a search (30 November 2026)

Status: **run on 30 November 2026** from an unpublished local build of `main` (never
pushed) that added a `search add-source` command, sending one approved
`POST …/searches/{search}/additionalSources`, and accepted searches with sources in the
action preflight. It ran against the same tenant and registration as earlier checks, on a
test case the tool created and then closed. The sources were the maintainer's own mailbox
and OneDrive, a mailbox with no hits, and one SharePoint site. Outputs, downloads and
traces stayed outside the repository and were removed afterwards; only shapes, status
codes and ratios are recorded here.

- **A search cannot be created without a source.** `POST …/searches` with
  `dataSourceScopes: "none"` answered **400** `BadRequest: At least one data source is
  required.` The same body with an `additionalSources` array inline gave the same 400, so
  the array is ignored on create. (Observed)
- **Adding a source.** On a search created with `allTenantMailboxes`, one
  `POST …/searches/{search}/additionalSources` per source answered **200**, where the
  documentation says 201. (Observed)
  - A typed `siteSource` with `site: {"webUrl": "<site-url>"}` was accepted. The answer held
    `@odata.type`, `@odata.id` (a `/v1.0/sites/{id}` URL), `id`, `displayName` (the site's
    title), `holdStatus: "0"` and a `createdBy` whose user and application were null; it
    held no `site` object. The search's read-back adds `site` with `webUrl`, `id`,
    `displayName` and `createdDateTime`. (Observed)
  - A typed `userSource` with `email` alone was accepted and read back as
    `includedSources: "mailbox"` and `siteWebUrl: null`, with `id` equal to the user's
    directory object id and `displayName` the person's name. The documentation's example
    shows `mailbox,site` and a OneDrive URL for the same request; this tenant did not do
    that. (Observed)
  - Each add set the search's `lastModifiedBy` to the signed-in user, with the tool's
    registration as its application, and moved `lastModifiedDateTime` to the time of the
    add. (Observed)
- **A person's OneDrive.**
  - `userSource` by primary address with `includedSources: "site"`: **400** `Unable to find
    site for user. Try again with includedSources set to 'mailbox' or with another user.`
  - The same by sign-in name (a different domain from the primary address): **400** `User
    source <address> with source type(s) $Site is already included.`, although the search's
    source list, read straight afterwards and again minutes later, showed no site source for
    that user, and the search's last-modified time had not changed.
  - A `siteSource` with the OneDrive URL (`https://<tenant>-my.sharepoint.com/personal/<name>`)
    was accepted, with the person's name as `displayName`, and estimates reported it as a
    location of subtype `OneDriveSite`.

  (Observed) So a OneDrive is added reliably as a site by its URL. Why Graph counted a
  `$Site` source that its list did not show is not known.
- **Duplicates.** Adding a user already present with `includedSources: "mailbox,site"`
  answered **400** `User source <address> with source type(s) $Mailbox is already
  included.`, and the list was unchanged. (Observed) A duplicate is refused per source type.
- **Sources change what is searched, and `dataSourceScopes` does not show it.** The same
  query was estimated on four searches, each created with `allTenantMailboxes`. (Observed)

  | Sources added | Locations searched |
  |---|---|
  | none | the whole tenant's |
  | one mailbox and two sites | about a thousandth as many, all of them the named sources |
  | one site | the whole tenant's, plus the site |
  | one mailbox with no hits and one OneDrive | a handful, with hits only in the OneDrive |

  A mailbox source replaces the tenant-wide mailbox scope, even when that mailbox has no
  hits; a site source adds to it. `dataSourceScopes` read `allTenantMailboxes` throughout.
  (Observed: counts; Derived: the rule)
- **Holds.** Every source read back `holdStatus: "0"`, whose meaning the documentation
  does not give. After every add, and before the close, the case's `custodians`,
  `noncustodialDataSources` and `legalHolds` each read empty to the last page, and the case
  closed normally with `case close`. (Observed) The portal's Hold policies tab was not
  checked.
- **Estimates over sites.** Sites appear in the Locations file with subtype `Site`, a
  OneDrive with `OneDriveSite`, and the search's mailbox locations with `PrimaryMailBox`,
  `ArchiveMailBox` or `SystemMailbox` as before. (Observed) A tenant-wide estimate in the
  same session had a failed mailbox location (`GatewayTimeout`, "could be transient"), as
  in #63. (Observed)
- **Item report of documents** (a search holding a mailbox source with no hits and one
  OneDrive site source, so every hit came from the OneDrive; no Teams context): the
  zip held the same Items, Locations, Settings and Summary files, with the same columns as a
  mail report; every row had `Workload` `SharePoint` and `Item class` `IPM.File`, with the
  file name, extension, original path, document link, document authors, created and modified
  times and `Native SHA 256` filled. (Observed) The header of an export's item report in
  field use of v0.7.1 has the columns `File name`, `File extension`, `Original path`, `SPO
  document link`, `Doc authors`, `Created`, `Last modified time` and `Native SHA 256`,
  spelled so, and also `Doc date created`, `Original file extension`, `Native MD5`, `File
  class`, `Compound path`, `Created by` and `Last modified by`; that report held no
  document, so which of `Created` and `Doc date created` a document's row fills was not
  seen. (Observed) PR 7.2's readers take `created` from `Doc date created` when it is not
  empty, else from `Created`. (Assumption) `parse items` read it unchanged, and keyed every row by
  the `Internet message ID` column, which documents fill; what that value is for a file is
  not known. (Observed)
- **Export of documents** (same search, `exportFormat: msg`, no Teams context): a report
  part and an items part. Documents were at `SharePoint/Items/<32 hex>.<original
  extension>`, in their native format (PDF and Word most, then Excel, OneNote, PowerPoint,
  zip and a few others), beside the `Exchange/Items/<32 hex>.msg` layout of mail; `msg`
  applies to mail only. The report listed slightly fewer items than the estimate, and the
  part held slightly fewer files than the report. (Observed) `export index` refused the
  part with "holds report files or other zips". (Observed) The part held users' own `.zip`
  documents, which the check takes for a nested report package; a document's `.csv` name
  cannot match the report names it looks for. (Derived, from the code)
- **Directory lookup for a OneDrive URL**, read with another client's token (the Azure
  command-line interface's), not yet with the tool's registration:
  - `GET /users/{address}` answered **404** for a primary address that is not the user's
    sign-in name.
  - `GET /users?$filter=mail eq '<address>'&$select=id,userPrincipalName` found the user.
  - Selecting `mySite` in that list query answered **400**: it can be read only on a single
    user.
  - `GET /users/{id}?$select=id,mySite` returned the OneDrive URL with a trailing slash,
    where the site source read back its `webUrl` without one.
  - An alias was found with `proxyAddresses/any(…)`, sent with `ConsistencyLevel: eventual`
    and `$count=true`. Whether the default query mode also serves it, as the documentation
    says for equality filters, was not tried.

  (Observed) Which permission the tool needs for these reads, expected to be
  `User.Read.All` (Docs), is still to be checked with its own token.

### PR 7.0: directory reads with the tool's own token (1 December 2026)

Status: **run on 1 December 2026** from the same unpublished local build, with a hidden
read added that sends one `GET` below `/v1.0/users`, against the same tenant and
registration. An administrator first added `User.Read.All` to the per-user Graph grants of
the registration's assigned users, and each grant read back with it. Only shapes and
status codes are recorded here.

- **The token carries every consented scope.** `auth login --browser` asked for
  `eDiscovery.ReadWrite.All offline_access openid profile`, and the returned Graph scope
  listed `eDiscovery.Read.All`, `eDiscovery.ReadWrite.All` and `User.Read.All`.
  (Observed) The tool therefore does not need to ask for `User.Read.All` at sign-in.
- **One user by object id or sign-in name.**
  `GET /users/{object id}?$select=id,userPrincipalName,mySite` and the same by the user's
  sign-in name each answered **200** with the same record, `mySite` holding the OneDrive URL
  with a trailing slash (`https://contoso-my.sharepoint.example/personal/<name>/`).
  (Observed)
- **A primary address that is not the sign-in name.** `GET /users/{address}` answered
  **404** `ResourceNotFound` ("User not found"). `GET /users?$filter=mail eq
  '<address>'&$select=id,userPrincipalName,mail` answered **200** with one match, with no
  `ConsistencyLevel` header. (Observed) The tool looks a person up by `mail` first, then as
  a sign-in name.
- **A user with no OneDrive.** An administrative account read `mySite: null`. (Observed)
- **Not observed:** what a stored sign-in does at its next refresh after its grant gained a
  scope (the maintainer signed in afresh); an alias lookup through `proxyAddresses` with the
  tool's token.

### Documentation reads for named sources (1 December 2026)

- `holdStatus` on a data source is documented as one of `notApplied`, `applied`,
  `applying`, `removing` and `partial`, with no numeric values; `"0"` appears only in the
  documentation's own example answers to `POST …/additionalSources`. (Docs) Reading `"0"` as
  not on hold is Derived. The action preflight refuses a source whose `holdStatus` is
  anything but `0` or `notApplied`.
- The `ediscoverySearch` methods list and add additional sources; remove methods exist for
  custodian and non-custodial sources only. (Docs) No documented call removes an additional
  source, and the tool's one `DELETE` releases a hold policy only (PR 8.3).
- `userSource.includedSources` takes `mailbox` and `site`; the documented example of adding
  a user by `email` shows `mailbox,site` and a `siteWebUrl`, where the tenant gave `mailbox`
  alone (Observed, above).
- `POST …/additionalSources` is documented as 201 Created; 200 was observed.
- No limit is documented on the number of sources on a search or on the length of its
  description. (Docs)

### Field test of v0.5.4: Teams channel coverage (#80)

Status: **run in field use of v0.5.4**. Outputs stayed outside the repository; only shapes
are recorded here.

- **Searched locations.** The Locations file of a tenant-wide estimate
  (`dataSourceScopes: allTenantMailboxes`) held locations of the subtypes `PrimaryMailBox`,
  `ArchiveMailBox` and `SystemMailbox` only. The group mailbox of the tested team, a team
  whose channels are all standard, was not among them. (Observed)
- **Known standard-channel posts were missed.** Terms present only in that team's
  standard-channel posts, in a thread root and in a reply, were not found. Reading the channel through Microsoft Graph confirmed that the
  posts still held the terms. (Observed) The thread root's term was only the start of a
  longer token in the post (Observed), so that miss alone could not show whether the root
  was searched (Derived). The follow-up below repeated it with the whole token, and a
  tenant-wide search missed the root too. (Observed)
- **Where channel posts are stored.** Standard-channel messages are journaled to the group
  mailbox of the team; shared-channel copies go to a system mailbox associated with the
  parent team; for private channels the page names both a dedicated private-channel
  mailbox and the members' mailboxes. One-to-one and group chat messages are stored in
  every participant's mailbox. (Docs: "Finding content in Microsoft Teams in eDiscovery" on Microsoft Learn)
- **So** the tenant-wide searches missed the tested team's standard-channel posts
  (Observed), and a search over every mailbox is not expected to find any team's
  standard-channel posts, since it does not list group mailboxes (Derived). One-to-
  one and group chat messages were found by other searches in the same field use.
  (Observed)
- **Not checked here:** private and shared channels (see "#89: private and shared
  channels" below).

### #89: a team's group mailbox as an additional source

Status: **run in field use after v0.5.4**, from the same unpublished local build as PR 7.0
(its `search add-source` sends one approved `POST …/searches/{search}/additionalSources`
with a given body). It ran on new searches created for the check in an open test case,
each holding the terms of the #80 test or the thread root's whole token, and on the same
team. Outputs and traces stayed outside the repository; only shapes and status codes are
recorded here.

- **A `userSource` naming the group mailbox is accepted.** A typed `userSource` with
  `email` set to the team's group mailbox address and `includedSources: "mailbox"`
  answered **200**. The answer and the read-back held `id` equal to the group's directory
  object id, `displayName` the team's name, `includedSources: "mailbox"`,
  `siteWebUrl: null` and `holdStatus: "0"`. (Observed)
- **A `unifiedGroupSource` is refused.** Typed `unifiedGroupSource` bodies with
  `includedSources: "mailbox"` and either `group: {"mail": …}` or a `group` binding
  (`@odata.bind`) set to the group's `/v1.0/groups/{id}` URL each answered **400**
  `BadRequest: Invalid @odata.type #microsoft.graph.security.unifiedGroupSource for the
  data source.`, and the search's sources and last-modified time stayed unchanged.
  (Observed) The `additionalSources` page documents only user sources (by `email`) and
  site sources; group sources are documented for custodians. (Docs)
- **Channel posts are then found.** With the group mailbox as the only source, an estimate
  found the reply that the tenant-wide search had missed, read back in an item report as
  `Item class` `IPM.SkypeTeams.Message` with `Conversation type` `Channel`. (Observed) With
  the thread root's whole token as the query, an estimate with the same source counted
  hits in the group mailbox's locations, while a new tenant-wide search on that token
  found nothing and its Locations file did not list the group mailbox. (Observed) No item
  report ran on the group-mailbox search for the whole token, so that its hits include
  the root is Derived from the token being present only in that post.
- **Locations.** Every location of those estimates was labelled with the group mailbox's
  address, with subtypes `PrimaryMailBox` and `SystemMailbox` and several distinct location
  ids, more than one per subtype. (Observed) The team had more members than there were
  locations, so the locations are not one per member (Derived). What each location holds
  is not known.
- **A second kind of hit.** The item report also held an item in a `SystemMailbox`
  location with `Item class` `IPM.File.UIOMessaging` and no `Conversation type`, filed
  under the same thread as the found reply. (Observed) What it is, and which term it
  matched, is not known.
- **Case hold and source lists read empty.** After each add, the case's `custodians`,
  `noncustodialDataSources` and `legalHolds` each read empty to the last page, and the
  source read back `holdStatus: "0"`. (Observed) Reading `"0"` as not on hold is Derived,
  as in PR 7.0.
- **So** a team's standard-channel posts can be searched by adding its group mailbox as a
  `userSource` by address, which, like any mailbox source, replaces the tenant-wide mailbox
  scope (PR 7.0). (Derived)
- **Not checked here:** private and shared channels (see "#89: private and shared
  channels" below).

### PR 7.1: `--team` with the tool's own build

Status: **run in field use** from a local build of the `named-sources` branch, after the
registration and each assigned user's Graph grant gained `GroupMember.Read.All` through
`contrib/create-purview-app.sh --apply` and the maintainer signed in again. It ran on new
searches in the same test case and on the same team. Only shapes and status codes are
recorded here.

- **The grant.** After the script ran, a second dry run planned no change, and the next
  `auth login --browser`, which asks only for `eDiscovery.ReadWrite.All`, returned a Graph
  scope that also listed `GroupMember.Read.All`. (Observed)
- **Group reads.** With that token, `GET /groups/{id}` and `GET /groups?$filter=mail eq
  '<address>'` (no `ConsistencyLevel` header), each selecting
  `id,mail,displayName,groupTypes,resourceProvisioningOptions`, found the team, with
  `Unified` in `groupTypes` and `Team` in `resourceProvisioningOptions`. (Observed)
- **A team-only search.** `search create --team` created the search and added the group
  mailbox under one approval; the add answered **200** and the source read back present.
  The action preflight accepted the search, and the estimate found the known
  standard-channel post and completed. (Observed)
- **A person and a team.** `search create --person --team` added both under one approval,
  each **200** and read back present. The estimate's Locations file listed locations
  labelled with the person's address and locations labelled with the group mailbox's
  address, each with subtypes `PrimaryMailBox` and `SystemMailbox`; the person's
  locations had no hits and were still listed. (Observed) So a named mailbox with no hits
  appears in the Locations file.
- **A person, their OneDrive and a site.** `search create --person --with-onedrive --site`
  read the OneDrive URL from the directory and added the mailbox, the OneDrive and the
  site under one approval, each **200** and read back present. The action preflight
  accepted the search, and the estimate completed with locations of subtypes
  `PrimaryMailBox`, `SystemMailbox`, `OneDriveSite` and `Site`; the comparison with the
  intended list raised no warning. (Observed)
- **No hold.** Afterwards the case's `custodians`, `noncustodialDataSources` and
  `legalHolds` each read empty to the last page. (Observed)
- **Not checked in this run:** a search with a dozen people, a duplicate site source,
  another permission for the group read, such as `Group.ReadBasic.All`, and a group that
  is not a team (see "PR 7.1: acceptance leftovers" and "`Group.ReadBasic.All` for the
  team lookup" below); private and shared channels (see "#89: private and shared
  channels" below).

### PR 7.1: acceptance leftovers

Status: **run in field use of v0.6.0**, on new searches created for each check in an open
test case; the two duplicate adds were sent from the unpublished local build of PR 7.0.
Only shapes and status codes are recorded here.

- **A dozen people, their OneDrives and a site.** `search create` with twelve `--person`
  flags, `--with-onedrive` and one `--site` planned 26 requests, the create and 25 source
  adds, under one approval. Every add answered **200** and read back present. (Observed)
- **Description length.** The description, holding the intended list of 25 sources, was
  about 2,600 characters, and Graph accepted and returned it. (Observed) No limit was
  reached, so the limit is still not known.
- **The estimate.** The action preflight accepted the search and the estimate completed,
  every location searched. Its Locations file listed locations of the subtypes
  `PrimaryMailBox`, `SystemMailbox`, `OneDriveSite` and `Site`, with several mailbox
  locations per person, and the comparison with the intended list raised no warning.
  (Observed) The plan and the `parse locations` table were still readable at this size.
- **A duplicate site source is refused.** On a new search that already held a site
  source, a second typed `siteSource` with the same `webUrl` answered **400**
  `BadRequest: The site source already exists.`, and so did one with a trailing slash
  added to the URL. The search's sources read back unchanged. (Observed, sent from the
  unpublished local build of PR 7.0, since `search source add` never sends a source that
  a read shows present) So a site add whose outcome was unclear can be sent again
  without adding a second copy. (Derived) A duplicate OneDrive, which is also a
  `siteSource`, was not tried.
- **A group that is not a team.** `search create --team` with the id of a Microsoft 365
  group that is not a team: the directory lookup completed, and a dry run returned
  `SourceRefused`, naming the flag's position and saying that the group is not a team,
  before any Purview write. (Observed)
- **Not checked:** what a sign-in stored before a grant change does at its next refresh;
  the portal's Hold policies tab on a case with sources; an alias lookup with the tool's
  own token; a duplicate OneDrive source.

### `Group.ReadBasic.All` for the team lookup

Status: **run once**, on a separate app registration made for the check, which requested
only the delegated Microsoft Graph permission `Group.ReadBasic.All` and was deleted
afterwards. The tool's own registration was not changed. A device-code sign-in consented
for one user; the token's scope listed `Group.ReadBasic.All` and no other Graph
permission, with the OpenID Connect scopes `openid`, `profile` and `email`. (Observed)

- **Both reads answer.** `GET /groups/{id}` and `GET /groups?$filter=mail eq '<address>'`
  (no `ConsistencyLevel` header), each selecting
  `id,mail,displayName,groupTypes,resourceProvisioningOptions`, answered **200** for a
  team, with `id`, `mail`, `displayName` and `Unified` in `groupTypes`. (Observed)
- **`resourceProvisioningOptions` is empty.** Each read returned the property as an empty
  list, for a team that reads `Team` there under `GroupMember.Read.All`. Without `$select`
  the property was returned empty too. (Observed)
- **So** `Group.ReadBasic.All` alone cannot tell a team from another Microsoft 365 group,
  and the tool keeps `GroupMember.Read.All`. (Derived)
- **Not checked:** `Team.ReadBasic.All` and `GET /teams/{id}` as the team check beside
  `Group.ReadBasic.All`; any other permission the group read's table lists.

### #89: private and shared channels

Status: **run in field use of v0.6.0**, on new searches created for the check in an open
test case. One existing root post was used from a private channel, about two years old,
and one from a shared channel, each in a team that hosts the channel; then one new root
post was written for the check in a new private channel with a single member. Each query
was a quoted phrase or token from the post's plain text, limited to Teams messages and to
the post's day or later. Outputs stayed outside the repository; only shapes are recorded
here. An older and a new private-channel post and one shared-channel post, in one tenant,
are a small sample.

- **Where the documentation puts them.** The eDiscovery page says private-channel
  messages "are stored in the Exchange Online mailboxes of all members of the private
  channel", and shared-channel messages in "a system mailbox associated with the shared
  channel", for which "you need to search the mailbox for the parent team". (Docs:
  "eDiscovery search for Microsoft Teams" on Microsoft Learn) The Teams page on private
  channels says otherwise: "Compliance copies of messages sent in a private channel are
  now delivered to the group mailbox (instead of mailbox of all private channel
  members)", and names a tenant migration to that model. (Docs: "Private channels in
  Microsoft Teams" on Microsoft Learn) It does not say which group mailbox, or what
  happens to copies made before the migration. Whether this tenant has been migrated was
  not read.
- **Shared channel, the host team's group mailbox.** A search created with `--team` of
  the team that hosts the channel found the post, in a `PrimaryMailBox` location
  labelled with the group mailbox's address. An item report listed it as `Item class`
  `IPM.SkypeTeams.Message` with `Conversation type` `Channel`. (Observed)
- **Shared channel, every mailbox.** A tenant-wide search found nothing. A few of its
  locations were not searched in full, and what they were was not checked. (Observed)
- **Shared channel, a member's mailbox.** A search created with `--person` of a current
  member of the channel found nothing, with every location searched. (Observed)
- **An older private-channel post, the parent team's group mailbox.** A search created with `--team`
  of the parent team found the post, in a `PrimaryMailBox` location of the group
  mailbox, listed by an item report as `IPM.SkypeTeams.Message` with `Conversation type`
  `Channel`. (Observed) This fits the Teams page's "the group mailbox" if that means
  the parent team's (Derived).
- **An older private-channel post, every mailbox.** A tenant-wide search returned the post from the
  `PrimaryMailBox` locations of several people's mailboxes; the item report listed it
  with `Conversation type` `Channel` and as many copies as those locations. (Observed)
  The group mailbox was not among the locations with hits, as for standard channels.
  Whether those people were the channel's members on the day of the post is not known:
  the channel's membership could not be read.
- **An older private-channel post, named mailboxes.** A search created with `--person`
  of the post's author and of one current member found nothing, with every location
  searched. (Observed)
- **A new private-channel post.** A search created with `--team` of the parent team
  found it in a `PrimaryMailBox` location of the group mailbox, and an item report listed
  it as `IPM.SkypeTeams.Message` with `Conversation type` `Channel`. (Observed) A search
  created with `--person` of its author, the channel's only member, found nothing, and
  neither did a tenant-wide search, each with every location searched. (Observed) These
  results are consistent with the change the Teams page describes. (Derived) When and
  why the older post's copies were delivered to people's mailboxes could not be
  determined.
- **Which team hosts the shared channel** was Derived: the channel was listed by
  `GET /teams/{id}/channels`, which returns the channels in a team, while channels shared
  into a team are listed by `incomingChannels` (Docs). Its `membershipType` read
  `unknownFutureValue` (Observed), the sentinel that Graph returns in place of `shared`
  unless the request carries `Prefer: include-unknown-enum-members` (Docs); reading it as
  `shared` is Derived. That the private channel was private on the day of the post is
  Derived from its own member events, which began before the post.
- **So** a search of the group mailbox of the team that hosts the channel found a post
  of each kind of channel: standard (above), private, old and new, and shared.
  (Observed) A search over every mailbox found none of the standard-channel, the
  shared-channel and the new private-channel posts, and returned the older
  private-channel post only from some people's mailboxes. (Observed) To search a team's
  channel posts, name the team with `--team`. (Derived)
- **A report request that timed out had started.** One item report's request got no
  answer before the timeout, and the command exited with `WriteOutcomeUnknown`, having
  found no new operation. Listing the operations again showed an operation of that
  report, which finished; `operation get --wait --check` downloaded it. (Observed) So the
  advice in that error, to list the operations again before sending again, is needed in
  practice.
- **Not checked:** replies in private and shared channels; a shared channel searched
  through a team it is only shared into; whether a new private-channel post is copied
  to a member's mailbox later; the dedicated
  private-channel mailbox that the eDiscovery page also names.

### #63: `parse coverage` on estimates from field use

`parse coverage` of the branch that adds it, on estimate zips kept from field use of
v0.5 and v0.6. Local reads only; nothing was sent.

- **Statuses.** Every row of every estimate's Locations file had the status `Succeeded`
  or `Failed`, and every `Failed` row had `ErrorWarning` text. (Observed) No other status
  was seen, so `parse coverage` counts a location as searched in full only on
  `Succeeded`; what another status would mean is not known.
- **Two estimates of one query.** Most of the locations that failed in either run were
  searched in full by the other, and one failed in both. (Observed) This agrees with the
  intermittent failures that #63 describes.
- **Estimates of different queries** were refused, as designed. (Observed)
- **Not checked:** a Locations file with a status other than those two; estimates of a
  search over named sources; whether Graph can estimate only some locations of a search.

### #115: old item report and export files refused with HTTP 400

Downloads from field use, through `download` and `operation get --check`.

- **Old files refused.** The download service answered the files of older item reports
  and exports with HTTP 400, while the files of newer ones downloaded. (Observed) The
  refusals began between two and three weeks after the operation; the cut-off is
  Derived from those ages and is not documented.
- **Estimates.** Estimate zips downloaded at every age seen. (Observed)
- **What the tool does.** A 400 on a file of an item report or an export created at
  least two weeks before, or of unknown age, is `DownloadLinkExpired`, whose message says the
  link has probably expired and names `purview report` or `purview export create`; on any
  other file, and on the download that follows a submission in the same run, it is
  `DownloadBadRequest`. Both keep the status 400. Two weeks is the age from which
  the tool gives that advice, because younger files downloaded (Derived).
  The `report` and `export create` plans say to download within about two weeks.
- **Not checked:** the exact cut-off; whether a 400 can mean something else on a file
  that has not expired; whether reading the operation again gives a link that works.

### #138: whether a failure names a subtype

Read from the Locations and Statistics files of estimate zips kept from field use. Local
reads only; nothing was sent.

- **Subtypes.** Every row of every Locations file had a `LocationSubType`, the `Failed`
  rows among them. Every Statistics error row had one too, and the Locations file of the
  same zip had rows for its location. (Observed) No failure
  without a subtype was found, so the entry that `parse coverage` keeps for one is a
  shape the files allow and field use has not shown.
- **Several rows of one subtype.** One `Location` value had rows of one subtype with
  different `LocationId` values. (Observed) `parse coverage` therefore compares rows by
  subtype and `LocationId` when it judges that entry.
- **Not checked:** whether the service ever writes an error or a `Failed` row with no
  subtype; whether a rerun lists the same rows for a location as the run that failed.

### #133: what an estimate's Summary says of its search

Read with `parse summary` from estimate zips kept from field use. Local reads only;
nothing was sent.

- **Names.** Each estimate's Summary file had the rows `Case Name`, `Search Name`, `Job ID`
  and `Is retry`. (Observed) `parse coverage` compares the first two across its runs.
- **Two searches with one query.** Estimates of two searches whose queries were equal and
  whose sources differed were accepted as runs of one query by v0.7.1. (Observed, as
  reported in #133)
- **Not checked:** what the Summary of an estimate gives after its search or case is
  renamed.

### #140: whether a Summary row identifies the search

Read from the Summary files of estimates and other reports kept from field use. Local
reads only; row names and comparisons, no values.

- **`Job ID` is the operation's id.** In every file it equalled the id of the operation
  the file was downloaded under, and two estimates of one search, in one case and with
  equal names, always had different values. (Observed) It cannot show that two runs are
  of one search.
- **No other row identifies the search.** The rows that name it are `Case Name` and
  `Search Name`; the rest are the query, times, counts and settings of the run.
  (Observed) `manifest.json` in the data directory records the case id and the operation
  id of a file and not the search's id. (Derived from the code)
- **What the tool does.** `parse coverage` refuses runs whose names differ, and
  `--allow-renamed` reads them with a warning and `sameSearchVerified: false`.
- **Not checked:** no pair of estimates on hand spans a rename, so what a Summary gives
  after one is an Assumption: the new name.

### #132: how Locations rows share a label

Read with `parse locations` from estimate zips kept from field use. Local reads only;
nothing was sent.

- **A search over every mailbox.** Many `Location` values had several rows: more than one
  `PrimaryMailBox` row, `PrimaryMailBox` with `SystemMailbox` rows, and `PrimaryMailBox`
  with an `ArchiveMailBox` row. (Observed) So one label carries a mailbox's primary,
  archive and system locations.
- **A search over one person** warned with `volume.warn_location_share` on each estimate
  in field use of v0.7.1, one of the person's own locations holding most of the hits.
  (Observed, as reported in #132)
- **Not checked:** whether every row of a site, or of a OneDrive, carries one `Location`
  value; the rows of a named mailbox that has an archive.

### #131: the Settings file of an estimate

Read with `parse summary` from estimate zips kept from field use of v0.7.1. Local reads
only; nothing was sent.

- **Rows.** Each estimate's Settings file had the rows `Premium features enabled`, four
  rows named `"All people and groups" including …` (`unlicensed and on-premises users`,
  `guest users`, `shared Teams channels`, `departed users`), and rows for categories, the
  query keywords report, partially indexed items and decryption. (Observed)
- **Values.** Each of those five rows had the value `true` or `false`; the Premium row
  wrote it `True` and the others `true`. (Observed) The `estimate` result reads them in
  any case.
- **Not checked:** an estimate of a case without Premium features. Whether a search over
  every mailbox lists the mailbox of a person who has left when the departed-users row is
  `true` was checked later (#78, below): it listed no inactive mailbox.

### #34: restricting a search by item class

- **Docs, not Observed.** Microsoft's keyword query reference lists the
  `ItemClass` email property with the syntax `itemclass:<class>*`, a prefix
  search; its operator table has `NOT property:value`, and says that only
  prefix searches are supported in `property:value` queries. Microsoft's
  pages on Copilot data in eDiscovery give the item classes of Microsoft 365
  Copilot conversations as `IPM.SkypeTeams.Message.Copilot.*`. None of
  these pages shows the two together in one query. (Docs)
- **Derived.** `--exclude-copilot` writes
  `NOT itemclass:IPM.SkypeTeams.Message.Copilot*` and `--only-copilot` the
  same without `NOT`, from those rules. (Derived)
- **Not checked:** whether Graph accepts the restriction in a search's
  `contentQuery`; whether it changes what a search of Teams messages
  collects; whether the item reports of such a search list no Copilot item
  class; how Graph or the portal writes the restriction back in a stored
  query (the guard reads the value unquoted or in quotes, in any case, and
  refuses any other form, so an action on a search whose query was
  rewritten otherwise would be refused with `KqlNotUnderstood`). An
  estimate of one new search with the restriction and one
  without, and an item report of each, would settle it (#34).

### Field use of v0.7.1: `export create --no-teams-context`

- **Observed.** `exportResult` with `additionalOptions: includeReport` was
  accepted and succeeded. Its report held about one row per item the
  latest estimate counted, so its items part downloaded under the default
  `export_items_per_estimated_item` of 10. `--no-teams-context` on
  `export create` is therefore no longer experimental.
- **Observed.** An export with Teams context on, in the same field use,
  held about 6.7 times its estimated count, inside the range already
  recorded for context on.
- **Observed.** On a search over named people, each person's mailbox held
  close to an even share of the estimate's Teams hits, as expected when
  each participant's mailbox holds a copy of a chat message (#85, Docs).
  The location-share check by source now allows for that split.
- **Observed.** A Teams-context export held items of the Microsoft 365
  Copilot classes (`IPM.SkypeTeams.Message.Copilot.*`). Whether
  `--exclude-copilot` (#34) keeps them out is still not checked.

### #78: inactive mailboxes

In field use of a build of v0.8.0 before its release:

- A search over every mailbox, whose Settings file had `"All people and groups" including
  departed users` set to true, listed no inactive mailbox in its Locations file; every
  sampled active mailbox was listed. (Observed)
- Graph accepted `POST …/additionalSources` with a `userSource` holding `email` and
  `includedSources: mailbox` for an inactive mailbox's address. The read-back had that
  `email`, `includedSources` `mailbox`, `holdStatus` `"0"`, an `id`, and a `displayName`
  of the person's name followed by ` (Inactive Mailbox)`. No custodian or non-custodial
  source appeared. (Observed)
- Three estimates of searches whose only source was that inactive mailbox each succeeded
  with zero items and a Locations file with no row at all, where a named active mailbox
  with no hits is listed: one with a query that matches nothing, one on the person's own
  address as a participant over a long window, and one matching any email over the same
  window with no participant. (Observed) A read-only Exchange Online `Get-Mailbox
  -InactiveMailboxOnly` read, outside the tool, listed an in-place hold on that mailbox
  and gave its `RecipientTypeDetails` as `SharedMailbox`. (Observed) So it was a shared
  mailbox, not a user mailbox, when its account was deleted. (Derived) `holdStatus` is the hold status of the data source (Docs), so its `"0"`
  does not describe the mailbox's hold (Derived). A read-only Exchange Online
  `Get-MailboxStatistics` read outside the tool, matched to the same mailbox on its
  `ExchangeGuid`, gave an item count on the order of 10^5. (Observed) The items' dates
  were not read, so whether they fall in the estimates' window is not shown. (Not checked)
  An inactive mailbox that was a user mailbox was not tried. (Not checked)
- Through Graph v1.0, estimates over an inactive mailbox added as a source found no item
  and listed no Locations row though the mailbox holds many items, so the tool cannot
  search a leaver's inactive mailbox. (Derived) Microsoft documents that an inactive mailbox's content stays searchable and
  exportable in eDiscovery while the hold or case that keeps it remains active (Docs).
  How the portal reaches it, and whether that route is one Graph v1.0 offers, were not
  tried here. (Not checked)

### PR 8.0a and 8.0d: a hold policy, its user source and a name in use

In field use of v0.9.0, on one consenting mailbox:

- `POST …/legalHolds` with no `contentQuery` answered `201 Created`. The answer's `status`
  was `pending` in lower case, `isEnabled` was `true`, `errors` was an empty array, and
  `contentQuery` was an empty string. The id was a hyphenated GUID. (Observed)
- A create with a `contentQuery` echoed it byte for byte in the answer. (Observed) The hold
  commands take an empty string as no query, and require the echo of a query sent to be
  equal to it. (Derived)
- `createdBy.user.id` held the creator's display name, not an object id, and
  `createdBy.user.displayName` was `null`. (Observed) So a hold's `createdBy` cannot
  identify the account that made it, and reconciliation of a hold matches by name.
  (Derived)
- The create's `Location` header, and that of the user-source add, named a host other
  than Graph's origin, in OData key form with `ediscoverycases` in lower case. (Observed)
  The tool's `Location` rule (`docs/SPEC.md` section 4.4) would refuse it, so the hold
  commands take the id from the answer's body and never follow the header. (Derived)
  Whether a review set's action answers the same way is for PR 10.0. (Assumption)
- `POST …/legalHolds/{id}/userSources` with `{"email", "includedSources": "mailbox"}`
  answered `201 Created` with `holdStatus` `applied`. A `hold get` about a minute later read
  the same source as `notApplied`, under a policy whose `status` was still pending.
  (Observed) So a source request's answer is not evidence that the hold applies; the
  result of `hold create` and `hold source add` takes `holdStatus` from a read after the
  requests. (Derived)
- Within ten minutes the policy read `success` and the source `applied`; a query hold read
  `applied` within about a minute. No retry was sent by this tool. (Observed) So no `hold
  retry` command is built (`docs/SPEC.md` section 12.5, question 4). (Derived)
- About a day after placement, both holds, the one with no query and the query hold,
  read `success` on a read by id, with the mailbox `applied` in each. (Observed) So the
  24 hours of the documented delay are settled for a mailbox: the status and the source
  reached their final state well within them. (Derived)
- `GET …/{case}/legalHolds`, the case's hold list, gave every hold `"status": null` and
  `"contentQuery": ""`, even a query hold whose read by id (`GET …/legalHolds/{id}`) gave
  `status` `success` and its non-empty `contentQuery`. The other keys were present.
  (Observed) So a hold's status and query come only from its read by id: `hold list` reads
  each listed hold by its id, an `AmbiguousHold` message gives no status, and `hold
  release`'s line about the case's other holds gives their ids alone. (Derived)
- The read user source's own `id` was not the user's directory object id. (Observed)
  Sources are matched by address. (Derived)
- A description holding `naming.marker` and a one-entry hold list came back byte for byte.
  (Observed) A description of a few thousand characters was not tried. (Not checked)
- A search source in the same case read `holdStatus` `0` while the case's hold had that
  mailbox applied, and an estimate over that mailbox succeeded. (Observed) So the action
  preflight needs no change for a case that holds both a hold and named searches
  (`docs/SPEC.md` section 12.5, question 12). (Derived)
- A second hold whose name a hold in another case already used was refused with `409`,
  code `Conflict`, and a message that repeats the name. (Observed) Hold names are unique
  across the tenant (Docs), and one case's hold list cannot show a clash with another case.
  `hold create` reports the 409 as `HoldNameInUse` with a fixed message, drops Graph's
  message, and sends no source request. (Derived)
- The `DELETE` of a hold: see "PR 8.3: releasing a hold" below.

### PR 8.3: releasing a hold

In field use of v0.9.0, on the two holds PR 8.0a's check placed (a query hold, then the
hold with no query, one mailbox each):

- Each was released with `hold release --yes --expect-digest <digest> --wait`. (Observed)
- Each `DELETE`, sent with no body, was accepted: the result read `deleteAccepted: true`.
  The tool sends `Content-Length: 0` and no `Content-Type`, and no `411` came back.
  (Observed) Whether Graph needs the length on the release, as it does on a case's close,
  remains Not checked, since a request without it was not sent.
- Each policy's read by id answered `404` within about three to five minutes of the
  request, which ended the wait. (Observed)
- After the second release, the case held no hold, custodian or data source, and the close
  notice named `case close`. (Observed)
- `case close --yes --expect-digest <digest> --wait` then closed the check's case: the wait
  ended with the case reading `closed` within a minute of the request. (Observed)
- The release plan of a hold placed before hold lists recorded a query digest read query
  `changed`, with its warning. (Observed) This is the designed behaviour: such a list
  records no query, so a hold with one cannot be shown to match it (`docs/SPEC.md` section
  3.5, "Query check"). (Derived)

In field use of a build of `main` after v0.10.0, on the hold with four sources that the
check of PR 8.0b and 8.0c placed (a person's mailbox, a team's group mailbox, a OneDrive
and a team site), which read `status` `error` at every read from some days after its
placement:

- The dry run sent five `GET`s and nothing else, and its plan gave `query: matches` and
  `scopeEqualsList: true`. (Observed)
- `hold release --yes --expect-digest <digest> --wait`, given the dry run's digest in a
  later run, was approved: the fields the digest covers had not changed. Both reads of
  the policy in that run, before and after approval, still gave `status` `error` with the
  one `PolicySyncTimeout` entry, and every source `applied`. (Observed)
- The `DELETE` answered `204` with no body and no `Content-Type` header. (Observed) So
  Graph accepts the release of a policy that reads `error` with a `PolicySyncTimeout`
  entry. (Derived)
- The reads by id that followed answered `200` with `status` `pending`, an empty `errors`
  and `isEnabled` `true`, then `404` with code `NotFound` within about two minutes of the
  request, sooner than the three to five minutes of the one-mailbox holds. (Observed) So a
  released policy can read `pending`, as a new one does, before it is gone, and a `200`
  after an accepted release does not show that the release failed. (Derived)
- The case then held no hold, custodian or data source, and the close notice named
  `case close`. (Observed) Whether each mailbox and site has left the hold in its workload
  is Not checked: the tool has no read of it once the policy is gone.

### PR 8.0b and 8.0c: placing a hold on a site, OneDrive and team

In field use of a build of PR 8.2's sites, OneDrives and teams, before its release, one
`hold create` placed a hold with four sources: a person's mailbox, a team's group mailbox,
a OneDrive and a team site.

- Graph answered `201` to the hold and to each source `POST`, in the forms the tool sends:
  `{"email": …, "includedSources": "mailbox"}` for both mailboxes, the team's group
  mailbox included, and `{"site": {"webUrl": …}}` for both sites, the OneDrive included.
  (Observed)
- The read back at once showed each source present, with `holdStatus` `notApplied`.
  (Observed)
- Some days later all four sources read `holdStatus` `applied`, while the policy itself
  read `status` `error`, with one entry in `errors`: a string holding JSON, whose
  `ResultCode` is `PolicySyncTimeout`, last updated within minutes of the placement. The
  hold list gave the same policy `status` `null` and an empty `errors`. `hold get` reports
  such a hold as not effective. (Observed) Whether content is preserved in that state is
  Not checked. A further `hold get` gave the same answer, and the policy still read
  `error` when it was released ("PR 8.3: releasing a hold"), so it was not seen to leave
  that state by itself. (Observed)
- Whether a query hold on a site is accepted, echoes its query and reaches `Success` is
  Not checked yet.

### PR 10.0 (partial): a review set, adds and their operations

In field use of v0.9.0, in a case made for the check (each point Observed unless labelled
otherwise):

- `POST …/{case}/reviewSets` answered `201 Created` with the review set's record. The id
  had the hyphenated GUID form (8-4-4-4-12). `createdBy.user` carried an object id, a
  display name and a user principal name, and `createdBy.application` the app
  registration. The `201` body held no `size`.
- The create's `Location` header named a host outside Graph's origin, in OData key form,
  as a hold's create did (PR 8.0a).
- `POST …/reviewSets/{set}/addToReviewSet` answered `202 Accepted` with an empty body and a
  `Location` on Graph's origin, path
  `/v1.0/security/cases/ediscoverycases('<case>')/operations('<op>')`: the case segment in
  lower case, in OData key form.
- The add's operation read `running` at once and `succeeded` within minutes. Its record
  had `action` `addToReviewSet`, `additionalDataOptions`, `itemsToInclude`,
  `cloudAttachmentVersion` and `documentVersion` (both `latest`), `createdBy` (a user with
  an object id; `application` `null`), and `reportFileMetadata` naming a file on a host
  that matches the download host pattern of `docs/SPEC.md` section 4.7.
- While the operation ran, `reviewSet` and `search` read `null`; the finished record had
  neither key. Every way tried to read them was refused with `400`: `$expand=reviewSet,search`
  and `$select` of either (no such property on `caseOperation`), a type-cast path segment
  with or without `$expand`, and the relationship as a path segment after the cast
  ("Specified HTTP method is not allowed"). So an add's review set and search cannot be
  read back from its operation through Graph v1.0 as tried. (Derived)
- Graph accepts an add to a review set while another add to it is still running; each was
  answered `202`.
- An add with `itemsToInclude` `searchHits,partiallyIndexed` succeeded with one report
  file.
- An add with `additionalDataOptions` `linkedFiles,messageConversationExpansion`, on a
  search limited to email, was accepted with `202` and finished `failed` with `resultInfo`
  `null` and no report file. The cause is not known.
- An estimate of a search over one named mailbox, whose query was a `sent>=` and `sent<=`
  range `AND kind:email`, finished `failed` at 0% with `resultInfo` `null` and no files.
  The same range without `kind:email` succeeded with its collection complete. The cause is
  not known.
- `POST …/reviewSets/{set}/export` answered `202 Accepted` with an empty body and a
  `Location` on Graph's origin with the path
  `/v1.0/security/cases/ediscoverycases('<case>')/operations('<op>')`, not under the
  `/v1.0/compliance/ediscovery/` path of Microsoft's documented example.
- The export operation's completion, fields and files are in "PR 10.0: two exports of a
  review set" below. A list of a review set's saved queries that holds any is not yet
  observed.

### PR 10.0: two exports of a review set

In field use, one review set was exported twice through Graph, once with
`exportStructure` `msg` and once with `pst`, both with `exportOptions`
`originalFiles,fileInfo` (each point Observed unless labelled otherwise):

- Both operations reached `succeeded` at 100%, read through the canonical operation route.
- The record's `@odata.type` is `#microsoft.graph.security.ediscoveryExportOperation`,
  with `action` `contentExport`. It has `outputName` as sent, `exportOptions` as
  `originalFiles, fileInfo` (with a space after the comma), `exportStructure`,
  `description` `null`, `createdBy` with the user's object id and `application` `null`,
  and `exportFileMetadata`. It has no `reviewSet`.
- `download` in v0.10.0 did not know that `@odata.type` and found no file on such an
  operation. A build that reads its `exportFileMetadata` fetched both report files, and each
  passed the length and zip checks, so `size` is the file's length, as for an export.
- The files: one `Reports-<case>-<review set>-StartReviewSetExport-<outputName>-<date>.zip`
  and `Items.1.001.<outputName>.zip` in both, and with `pst` also
  `PSTs.001.<outputName>.zip`. Their download URLs have no query, as an export's do.
- Each report zip holds one `Items_0_<date>.csv`, a Locations, a Settings and a Summary
  file, each with a byte-order mark. The Summary has `Job ID`, `Case Name`,
  `Review Set Name`, `Export Name` and an empty `Query`; it has no `Search Name`.
- The items file has one row per file of the review set, attachments as rows of their
  own: `File class` is `Email`, `Attachment` or `Conversation`, and `File ID`, `Parent ID`,
  `Family ID` and `Target path` are filled where they apply. The two exports list the same
  `File ID`s and differ only in `Location ID`, `Target path`, `Status` and `Error detail`.
- With `msg`, every row, attachments included, has a `Target path` of its own below
  `Exchange` or `SharePoint` in the items part, and the `Status` `Successful`.
- With `pst`, the `Target path` of mail and conversations is in a `.pst` in the `PSTs.`
  part, and that of files from SharePoint in the items part. An email's attachment has no
  `Target path`, the `Status` `Skipped` and `Skipped email native attachment` in `Error
  detail`.
- Every such attachment was found inside its own email in the `.pst`. About nine in ten had
  the `Native SHA 256` of their row, members of attached zip files included. The rest are
  attached emails, each found by its Internet message ID; their bytes were not compared.
  So in this export the skip was no loss, and a count of failures leaves out rows with this
  reason alone (Derived).
- `download` in a build of `main` fetched the `PSTs.` part and the items part of the `pst`
  export, and each passed the length and zip checks. The entries of both are stored, not
  deflated.
- The items part held only the files from SharePoint, as
  `SharePoint/Items/<GUID>.<extension>`.
- The `PSTs.` part held one entry, `Exchange.001.pst`, for one mailbox, with no address in
  its name. Its header has `wVer` 23 and `bCryptMethod` 1, which are Unicode and the permute
  method (Docs, MS-PST). Its messages lie in one folder, `Items`, and are as many as the
  `Email` and `Conversation` rows. Every `Conversation` row had the `Item class`
  `IPM.SkypeTeams.Message`, and as many messages in the `.pst` had that class.
- Each message has `PidTagInternetMessageId`, written exactly as the row's `Internet
  message ID`: in angle brackets for `Email` rows, without them for `Conversation` rows.
  No id repeated among these messages. Every recipient row had `PidTagSmtpAddress`; a few
  messages had no recipient table. The row's `Target path` holds `Items` and one more
  segment after the `.pst` name; that segment is not always the subject.
- Not checked: the content part of the `msg` export, and whether copies of one message share
  an Immutable ID, since no id repeated.

### Past exports made in the portal

Several exports that people made in the Purview portal for data subject access requests were
read with libpff and the Python standard library, outside this repository.
Each point is Observed on them unless labelled otherwise; none was made by this tool.

**Packaging**
- A `PSTs.NNN.<export>.zip` part holds the `.pst` files, an `Items.1.NNN.<export>.zip` part
  what is not in one. Every `.pst` entry is stored, not deflated, and the largest is several
  gigabytes. An export of several mailboxes, split by location, has a `.pst` per mailbox, and
  a large mailbox more than one.
- Every `.pst` has `wVer` 23 and `bCryptMethod` 1: Unicode and permute (Docs, MS-PST).
- libpff read every item with no error, and found none outside the folders.
- Folders keep the mailbox's tree, up to seven deep, `Recoverable-Items` included, with a
  hyphen for each space. No Teams message was in any `.pst`.

**Joining a `.pst` to the report**
- By part, `.pst` entry and Internet message ID, every item joined a row and every row an
  item. The rest of `Target path` is the item's folder path, for all but a few in ten
  thousand, then a segment made from the subject, equal to it for about nine in ten.
- Fewer than one ID in a hundred repeated in one `.pst`. Each repeat had as many rows as
  items. The rows of a repeat always differed in `Location ID`, `Immutable ID` and size,
  some also in the received time or `Has attachment`; most had one `Target path`.
- Every recipient row has `PidTagSmtpAddress`. A few items have no recipient table.
- Under one attachment in a hundred is an attached message (`PidTagAttachMethod` 5).
- Nearly every item has an HTML body; one had plain text and compressed RTF alone.

**The `Items.` part**
- With friendly names, entries keep their folder path and a name made from the subject, title
  or file name, with no 32-digit name. Documents lie below `SharePoint`, and can be `.zip`,
  `.csv` or `.msg` files of a person's own.
- Teams content lies below `Exchange/<mailbox>/TeamsMessagesData`, and some in
  `Recoverable-Items/SubstrateHolds`: HTML files, pictures, and JSON with the class
  `IPM.File.TeamsConversation`.
- Fewer than half the HTML files of one export are transcripts; the others are fragments
  with no message header. A transcript holds from one to about a dozen messages, each a
  `div` of class `message` with the author as `Name <address>`, a date, a time, recipients,
  paragraphs, reactions and file links.
- A transcript's date is `M/D/YYYY` and its time `h:mm AM`. The first message's agree with
  the row's `Date`, which is UTC, to the minute.
- A transcript's row has the class `IPM.SkypeTeams.Message`, an `Immutable ID` and usually a
  `Conversation name`, and seldom an Internet message ID.

**The report**
- `Status` is `Successful`, `Skipped` or `Retrieval error`. `Error detail` gives the reason,
  such as `Failed to download item`, that the item no longer exists, that it is a folder,
  `Internal error` or `File size is too large`. Such rows have no `Target path`.
- The Settings files show the options people chose: PST, HTML transcripts, cloud attachments,
  splitting by location, folder paths, condensed paths and friendly names, with decryption
  off.

### PR 10.1: review-set reads

In field use, before release:

- In a case that is not an eDiscovery (Premium) case, `GET …/{case}/reviewSets` answered
  `400 BadRequest` with the message "Cannot support review set operations in the content
  search case". (Observed) `review-set list` on other cases answered normally. (Observed)
  `review-set list` and `review-set get` therefore turn that answer into a fixed message
  saying the case does not support review sets, keeping Graph's code and status and
  printing none of Graph's text. (Derived)

### Issue 127: NEAR in a search query

In field use of v0.9.0, on a search over one consenting mailbox (a named search):

- `search create` with a `contentQuery` of the form `"<a>" NEAR(n=10) "<b>"`, two quoted
  terms, was answered `201 Created`, and the mailbox source was added. (Observed)
- The search's estimate succeeded with its collection complete. (Observed)
- Over the same mailbox and the same two common terms, the `NEAR` estimate counted about
  four fifths of what the estimate of `"<a>" AND "<b>"` counted, and that one about three
  tenths of what `"<a>"` alone counted. (Observed) That `NEAR` matched a subset of what the
  `AND` of its operands matched, and so the guard reads a `NEAR` pair as that `AND`, is
  Derived from these counts, on one mailbox.
- `ONEAR` was not tried. (Not checked)
- How Purview counts words for `n`, and whether it counts the operands themselves, is not
  documented here. (Not checked)
- Not tried (Not checked): unquoted words, phrases of several words, a prefix with `*`,
  `NEAR` beside a restriction or a Boolean operator without parentheses, a pair in
  parentheses joined to the rest of a query with `AND`, `OR` or `NOT`, a search with
  OneDrive, site or team sources, and `NEAR` in a hold's query. The tool accepts
  unquoted words and phrases as operands and a pair in parentheses of its own anywhere
  in a query, each an Assumption, on any named search, and refuses the rest
  (`docs/SPEC.md` section 6.3).

### PR 10.2: two adds to a review set

In field use of the tool built from `main`, on one consenting mailbox, in a case made for
the check: one add with `--no-teams-context` and one with `--teams-context`, of the same
search (each point Observed unless labelled otherwise):

- Both requests, `{"search": {"id": "<search>"}, "itemsToInclude": "searchHits"}` with and
  without `additionalDataOptions` `messageConversationExpansion`, were answered `202
  Accepted` with a `Location` that passed the tool's rule (`docs/SPEC.md` section 4.4).
  The operation read through the canonical route built from that header answered, and
  each operation reached `succeeded` within tens of minutes.
- `messageConversationExpansion` alone succeeded (PR 10.0's add that failed also sent
  `linkedFiles`).
- The operation record's keys were `action`, `additionalDataOptions`,
  `cloudAttachmentVersion`, `completedDateTime`, `createdBy`, `createdDateTime`,
  `documentVersion`, `id`, `itemsToInclude`, `percentProgress`, `reportFileMetadata` and
  `status`, with the `@odata` keys; `reviewSet` and `search` were not returned, so the
  tool's result read `relationships: "unread"`. A trace of the operation read showed
  Graph's answer held exactly those keys with `@odata.context` and `@odata.type`, and no
  `reviewSetId`, `searchId` or `collection`: `operation get` adds those three to an add's
  record itself, so they hold nothing of Graph's.
- With no `additionalDataOptions` sent, Graph echoed `"additionalDataOptions": "0"`, a
  string. The tool's operation check, which counted only absent, `null`, empty and `none`
  as no option, refused that add with `UnexpectedLocation` ("not the add that was
  sent"); `0` now counts as no option too. With `messageConversationExpansion` sent, it
  echoed `messageConversationExpansion`. `itemsToInclude` echoed `searchHits` in both.
- `reportFileMetadata` held one file per add, named `Reports-…-AddToReview-….zip`. Its
  `size` was about the search estimate's indexed size: about 1.0 times without Teams
  context and about 1.07 times with it. It is not the file's length: the download answered
  `200` with a `Content-Length` of about 5% of that `size`, and the body ended there, whole.
  So `size` is most likely the size of what was added (Derived). The tool compared the
  download with `size` and stopped with "the download ended after N bytes, but the size
  Graph gave is M"; `download` now checks an add's file against `Content-Length` and the
  limit for a file of unknown size, and reports `size` as `declaredSize`.
- Each report zip held Items, Locations, Settings and Summary CSV files, as an item
  report does, but its items files are named `Items_1-<date>.csv` (and `Items_2-…` in the
  larger one), not `Items_N_*.csv`, so `parse items` refused the zip ("not an item report
  zip"). The items files had the item report's columns, `Item class` and an id column
  among them. The report reader now takes `Items_N-*.csv` as items files too, so
  `parse` reads an add's report given by its path; found by case and operation ids it
  is still never read as a search's report. The keys of the add's Settings file were not
  compared with an estimate's (Not checked); `parse summary` lists whatever rows it has.
- Teams context, compared by item id: the `--teams-context` add listed every item of the
  `--no-teams-context` add plus about 1.3% more, mostly Teams messages, some mail items and
  one meeting; no item was only in the add without Teams context. So
  `messageConversationExpansion` gives a review set the messages around Teams hits, as an
  export's Teams context does (Derived from these two adds).
- A build with only the comparison with Graph's `size` removed downloaded both add report
  files in full: the `Content-Length` check, the zip central-directory check and the size
  limits passed, and the files were published.

### PR 9.0 and PR 9.15: PST exports and the further options

In field use, one small search over a person's mailbox and OneDrive was exported several
times with the tool: twice with `--format pst` (with and without Teams context), and as
`.msg` with all six further options, with all but `--cloud-attachments`, and with
`--cloud-attachments` alone. Every part was downloaded and read with `export index` and
`export read`. Each point is Observed on these exports unless labelled otherwise.

**The request and its echo**
- Graph accepted every body, and each export reached `succeeded` with `collection`
  `complete`.
- Read back without the `Prefer` header, `additionalOptions` gave every value sent, in
  another order: `includeReport` and the values from `htmlTranscripts` on by name, none as
  `unknownFutureValue`. So `optionsEcho` was `verified` for each export with a further
  option; the tool does not check it for the others.

**Rows and parts**
- Each part was a `Reports-` file, an `Items.1.001.<export>.zip`, or a `PSTs.001.<export>.zip`
  for PST. Every entry is stored, not deflated.
- Every exported file or `.pst` item had exactly one report row, and every row an item or a
  reason it was not exported, in all of them. The rows of an export without Teams context
  were as many as the estimate's items; Teams context added about 1%.
- The parts came to 1.1 times the estimate's size, 1.5 times with `--cloud-attachments`
  alone and 1.3 times with all six.

**PST**
- One mailbox gave one `Exchange.001.pst`, with no address in its name, `wVer` 23 and
  `bCryptMethod` 1 (Unicode and permute). All items are in one folder, `Items`; the
  mailbox's own folders are not kept.
- Teams messages and Copilot conversations are items of the `.pst`, with the classes
  `IPM.SkypeTeams.Message`, `IPM.SkypeTeams.SystemMessage` and
  `IPM.SkypeTeams.Message.Copilot.*`. In exports made in the portal they were in the
  `Items.` part.
- Each item has `PidTagInternetMessageId`, exactly as in its row, and no id repeated, so
  what copies of one id share is still not shown (Not checked). The row's `Target path` has
  `Items` and one more segment after the `.pst` name.
- More than 99% of the recipients had an address.
- `export read` and libpff gave the same items, and agreed on every field libpff gives.
  libpff's Python binding gives no recipients or attachments for a Teams item.
- The `.msg` export with Teams context held the same items. Read by this tool, they had the
  same people, times, attachments and bodies in both formats. Where an item has no subject,
  Purview writes `(No Subject)` in the `.pst`.

**The further options**
- With `htmlTranscripts`, Teams messages come as HTML files of one or more messages.
  `export read` gave as many messages from them as the other exports have Teams items.
- A transcript can hold its pictures as `data:` addresses. Two were above 8 MiB, with
  under 1 MiB beside the pictures.
- With `cloudAttachments`, linked files come below `SharePoint` with a row each. Some rows had
  no file and the reason `Failed to download item`.
- With both, pictures and HTML fragments of cards (`ac-adaptivecard`) come as files of their
  own with the class `IPM.SkypeTeams.Message`. Neither option alone gave any.
- With the four that set names and folders, entries are deeper and named from subjects and
  file names.

**JSON files in the `Items.` part**
- Every export, PST included, had a JSON file of the class `IPM.File.TeamsConversation` for
  each of many Teams conversations, and a few of the class `IPM.File.UIO`, about a meeting.
- The first holds `content`, the text of messages, and `properties`, with their
  Internet message IDs, senders, times, mentions and links. Every id listed was the id of an
  item in the PST export, so their messages are read from there. `export read` lists the
  files as `notUnderstood`.

**Not checked:** `--format pst` with one of the six options; each option other than
`cloudAttachments` on its own; a mailbox large enough for a second `.pst`.

### PR 9.8: partially indexed items in an export

The search of the section above, exported as `.msg` without Teams context, once with
`--include-partially-indexed` and once with `--advanced-indexing` too (each point Observed
unless labelled otherwise).

- Graph accepted both bodies. Read back without the `Prefer` header, `exportCriteria` was
  `searchHits,partiallyIndexed`, and `additionalOptions` gave `includeReport` and
  `advancedIndexing` by name.
- **Without advanced indexing** the report had every row of the plain export and about one
  more for every four. None of these was within the query's dates; they spanned several years.
  So the export holds the partially indexed items of the locations, not those the query might
  match (Derived). They were mail, meetings and OneDrive files, `Successful` like any other.
  The parts were about seven times the estimate's size.
- **With advanced indexing** the report had the rows of the plain export and no other. So
  Purview exported only what the query found once it had indexed them (Derived).
- The estimate gave 0 for `unindexedItemCount` and `unindexedItemsSize`. The tool sends
  `statisticsOptions: includeQueryStats`; the documentation has `includeUnindexedStats` for
  these. That an estimate with it gives their size is Not checked.
- The default item limit of ten rows for each estimated item allowed both.
- `export read` accounted for every row and entry of both.

### Downloading a file twice

In field use of the tool built from `main` (#188), from a case already closed: an
estimate's report file and an add to a review set's report file were each downloaded
twice in a row, and both downloads of each gave the same length and SHA-256 (Observed).
`download` relies on this when it records a file found on disk only after a fresh
download of it matches (`docs/SPEC.md` section 4.7, "Recovery"). Whether an export's
parts and an item report's file are the same bytes on a second download is Not checked;
if they were not, recovery would refuse with `TargetExists` and `--overwrite` would
download the file again.
