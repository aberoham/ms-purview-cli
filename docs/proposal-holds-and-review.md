# Proposal: holds, and review outside the portal

Status: draft for review. It answers #61 (holds) and #62 (review sets), and builds on #59
(named mailboxes). Once agreed, its parts move into `docs/SPEC.md` sections 1, 3.5, 4.3, 6,
7.5 and 11, `docs/safety.md` and `AGENTS.md`, and this file is removed.

## Summary

- **Holds become a capability.** The tool places a hold on named mailboxes and sites, says
  whether it has taken effect, and releases it. Release can lose content, so a person
  approves it, by Touch ID where the build supports it.
- **Review moves to this computer.** #62's "review sets" becomes review of an export
  outside the Purview portal, in other tools.
  - Graph v1.0 documents no method to list, read or tag one document in a review set, and
    Purview says a review set cannot be deleted from its case.
  - The tool supplies the steps around the review: the reviewed input, a decisions file, a
    check, a person's sign-off and the deliverable.
  - How the decisions are reached is outside the tool.
- **Approvals stay one request at a time, or one known list.** A request whose path depends
  on an earlier response gets its own approval after that response.

## Evidence

From one tenant's unified audit log for eDiscovery, one month (Observed in the audit log). It
shows habits in that extract, not a population.

- Every hold created had an empty query field, which Graph documents as holding all content
  in the locations. Some had both mailbox and site
  locations, some a mailbox alone, and some showed no locations at creation.
- Most hold updates showed no visible change in the log; some changed mailbox and site
  locations.
- No release of a hold appears in the extract.
- Holds appeared both early in a case and after an export.
- Some cases repeated search and estimate several times before exporting. A minority used
  review sets, and some of those tagged by query.

From Microsoft's documentation (Docs):

- **Holds in Graph v1.0.**
  - A hold policy is created with `POST …/legalHolds`, taking `displayName`, `description` and
    `contentQuery`; the documented example answers with `status` `pending`.
  - Mailboxes are added with `POST …/legalHolds/{id}/userSources`, and sites with
    `…/siteSources`. Sources cannot be given in the create body.
  - `status` is `Pending`, `Success` or `Error`, beside `isEnabled` and `errors`.
  - `DELETE …/legalHolds/{id}` answers 204. Graph's page says nothing about content.
- **Holds in Purview's guidance.**
  - A hold can take up to 24 hours to take effect, and hold policy names are unique across
    the organisation.
  - Deleting a hold policy releases its locations and can lead to permanent deletion of
    preserved content.
  - Removing a location from a hold starts a 30-day delay hold, after which content can be
    purged.
  - For a hold with a query, content outside the query is cleared every 7 to 14 days.
- **Review sets in Graph v1.0.**
  - List, create, get and update review sets.
  - `addToReviewSet`, `export` of the whole set, create and list queries, and `applyTags`,
    which tags every document a query matches.
  - No per-document list, read or tag method; beta has a `files` list.
  - Purview's guidance says a review set cannot be deleted from its case and items cannot be
    removed from it.
- **Data subject requests.** Microsoft advises one case per request, a search on the
  person's identifiers, and removing or redacting other people's personal data before
  delivery.

## Writes: approval, recording and resuming

Section 6.2 stays: one approval authorizes exact bytes, sent once, and only `GET`s reach
Graph before it. Two additions:

1. **Lists.** A plan may hold an ordered list of requests whose paths and bodies are all known
   before approval. One approval sends them in order, each at most once, stopping at the first
   refusal, interruption or unclear outcome.
2. **Dependent steps.** When a request's path needs an id from an earlier response, the
   command stops after that response. It then plans the next list with concrete paths and
   asks again. `hold create` works this way: approve the policy, then approve its sources.
   - A person who declines the second approval is told that the policy exists, and which
     locations are not yet added.
   - `--dry-run` shows the later paths as unresolved and sends nothing.
   - `--no-write` refuses offline.

**Recording.** Before a write is handed to the transport, the command records its identity in
an attempt journal in the data directory. Afterwards it records the outcome: succeeded,
refused, unknown, or never attempted.

- Reconciliation uses `GET`s only, and reports incomplete reads and look-alike matches as
  such.
- A missing resource never clears an unknown attempt.
- A later run resumes only steps the journal shows as never attempted, under a fresh plan and
  approval.
- Marking a step "may have been sent" is one atomic, durable change, made by creating the
  step's record exclusively. Only the process that makes it may send, so two runs resuming at
  once cannot both send a step.
- If the journal is unavailable, the command asks for reconciliation by hand.
- Section 4.3's handling of refused connections, 408, 429, redirects, unreadable success
  responses and 401 is kept. Tests cover a process that dies after sending and before
  recording, and two processes resuming at once.

## Holds

### Commands

- **`hold list <case>` and `hold get <case> <hold>`** (read). Each shows:
  - the policy id, name, query or "all content";
  - status, whether the hold is enabled, and errors;
  - the mailboxes and sites, each list read to its last page through links to that list
    only.

  These replace the planned phase 6 `inventory holds`.
- **`hold create <case> --name NAME --mailbox ADDRESS... [--site URL...] [--query KQL]`**
  (write, two approvals).
  - The case must be active and pass the same ownership rule as `case close`, or
    `--any-case`.
  - The plan shows the case id, the exact query or "all content", and every intended
    location.
  - Names are unique across the organisation. A matching name found in this case is refused
    rather than adopted. A name used in another case shows up only as Graph's refusal.
  - The description carries `naming.marker` and the intended locations. These are editable
    metadata, a convenience for a person and not proof of anything.
  - **The result says "preservation confirmed" only when** every intended addition
    succeeded and a full read after the last addition shows exactly the intended locations,
    `isEnabled`, `Success` and no errors. Otherwise it says "distribution unverified", or
    "incomplete", with the policy id and the outstanding locations.
  - `--wait` polls up to `--wait-timeout`, which defaults to 24 hours.
- **`hold release <case> <hold>`** (write: one bodyless `DELETE …/legalHolds/{id}`).
  - The hold resolves to a fixed case and policy id.
  - The plan shows its actual locations, read to the last page, with its query, enabled
    state, status, errors, ownership basis, and the other holds in the same case with their
    queries and states.
  - Refused when:
    - a read is incomplete or malformed;
    - the hold is `Pending` or its distribution is unclear;
    - it has errors.
  - Unless `--any-hold`, the hold must carry `naming.marker`. `--any-hold` waives only that
    check.
  - The effects say: "Deleting this policy releases all the listed locations. Microsoft
    describes a 30-day delay hold when a location is removed from a hold; preserved content
    may afterwards be permanently deleted. Other holds in this case are listed; they may hold
    less than this one. Other cases and retention policies were not checked."
  - Approval is described under "Who approves" below. `--yes` is refused.
  - After approval the same reads run again, and every refusal above applies again, the
    marker check included unless waived. A change to any fact the plan showed discards the
    approval and needs a new plan. That covers the hold's locations, query, enabled state,
    status and errors, and the other holds in the case.
  - A change between that last read and the `DELETE` cannot be excluded unless Graph offers
    a conditional delete that a change to the hold's sources also invalidates. That is a
    live-check question. Whenever Graph supports any condition on the `DELETE`, the command
    sends it with the condition it verified, even if that condition does not cover source
    changes. The plan warns of every change the condition does not cover, such as another
    hold in the case changing or disappearing after the last read, and says that edits to the case's holds
    must be coordinated until the release is done.
- `case close` keeps its checks: custodians, non-custodial sources and holds must all be
  empty, before and after approval. Closing a case is never an implicit release.

### Rules that change

- **Section 1:** "Placing or releasing holds" leaves the non-goals. "The tool never places a
  hold" becomes "the tool places and releases holds only through `hold create` and
  `hold release`".
- **Section 4.3, adding each route in the phase that ships it:**
  - `POST …/legalHolds`;
  - `POST …/legalHolds/{id}/userSources` and `…/siteSources`;
  - bodyless `DELETE …/legalHolds/{id}`, with 204 as success.

  Removing one source stays outside `WriteRoute::ALL`. The exact-route test, the source
  scan, `AGENTS.md` and `docs/safety.md` change with each route.
- **Section 6.5** ("No holds") becomes "Holds", with the rules above.
- **Section 4.3 and the guard.** The generic-query guard does not apply to a hold's query. A
  broad hold preserves more. For a hold with a query, the plan warns that Microsoft clears
  content outside the query every 7 to 14 days.
- **Case description.** The default case description stops saying the case has no holds. A
  create plan says "Creating this case places no hold".

### Not in the MVP

- Changing a hold: `PATCH` of the query, adding or removing one location. To replace a hold,
  create and confirm the new one before releasing the old one.
- Finding a person's OneDrive from their address. `--site` takes the site's address.
- Custodians, custodian holds, notifications and `retryPolicy`.

## Review outside the portal

### How it fits together

1. `export create`, as today.
2. `review input <case> <export-op> --out DIR`. It runs `export read` with fixed options and
   writes:
   - the items as JSON Lines, each keyed by part and entry;
   - a **scope manifest** giving:
     - the case, the export operation and its parts;
     - the report;
     - the read options;
     - counts of items read, unreadable, cut or truncated;
     - the SHA-256 of the JSON Lines.

   The tool does not trust this folder afterwards: anything that can write it could change
   it, the scope manifest included.
   - `review approve <case> <export-op> <decisions>` takes the case and export operation
     from the person approving, not from the folder, and shows them in the approval prompt.
   - It reads that operation from Graph (a `GET`) for its list of parts and their sizes, and
     checks the downloaded parts against that list and their recorded SHA-256.
   - It rebuilds the input from those parts with the fixed read options, and refuses unless
     the result matches the input's digest. The approval records the case, operation, part
     list and report it verified.
   - `review pack` repeats the local checks (parts, SHA-256, rebuild, digest) against the
     approval's record, without contacting Graph.
3. A reviewer, working in other tools, writes a **decisions file**.
4. `review check` validates the decisions against the manifest and the input.
5. A person approves with `review approve`, which binds the manifest, the decisions, the
   format version and the pack options.
6. `review pack` builds the deliverable.

Steps 3, 4 and 6 send nothing to Graph. Step 5 sends one `GET`
for the export operation, and `review pack` verifies locally against the record the approval
made.

### Decisions file

Versioned. One line per item:

- `part` and `entry`;
- `decision`: `responsive`, `not-responsive` or `needs-person`;
- `reasons`, kept private and never delivered;
- `redact`: ranges, each a zero-based half-open pair of Unicode scalar offsets into the
  exact decoded body in the input;
- `reviewer`, which the reviewer supplies and the tool does not verify;
- `decidedAt`.

`review check` refuses:

- a key the input does not have, or a duplicate key;
- an item with no decision;
- a range that is invalid, overlapping or outside its body;
- an input whose SHA-256 differs from the manifest;
- an input that does not account for the export: every part the export operation lists must
  be read, and every row of the export's report must match an item or carry a stated reason
  for its absence. An unexplained omission is refused.

Unreadable, cut or truncated items must be decided `needs-person`. The check reports counts
by decision. Such an item cannot be packed from this input; a person obtains the complete
item, through a new export and a new input, and the review restarts for it.

### Sign-off and the deliverable

- `review approve` shows the exact material that would be delivered: each responsive body
  with its redactions applied. It records the approver and the digests of the manifest,
  decisions and options.
- `review pack` repeats every check on the same bytes it uses. It refuses:
  - when there is no approval for those digests;
  - when any item is still `needs-person`.

  It builds in a fresh private directory and publishes only a complete pack: approved body
  text with a fixed `[redacted]` marker, under opaque item ids, and a manifest of each
  output's SHA-256.
- Headers (sender, recipients, subject) are not delivered in the MVP, because they identify
  other people and are not yet reviewable. Delivering them, or the original `.msg` files and
  attachments, is a later item.

### Who approves

Exported mail is written by other people, and the tools that read it must treat it as
untrusted. A typed name does not prove a person approved: any process with a terminal can
type it. An approval file beside the decisions can be written by anything that can write the
folder.

- **The design.** On macOS, `hold release` and `review approve` ask for Touch ID, with a
  prompt that names the hold, or the decisions digest. Only a person can give a
  fingerprint.
  - `review approve` signs its approval with a key that only that prompt releases, so
    `review pack` can verify it.
  - This needs the signed build to use the protected keychain. `entra` does that through a
    signed app bundle with keychain entitlements; this tool's build is a bare signed binary
    today. Whether a Touch ID prompt alone works from it is a live check.
- **Until that lands,** `hold release` and `review approve` need a person at an interactive
  terminal typing the hold's or case's name, and the documentation says plainly that this
  does not stop another process that has a terminal.
- **In every case**, the commands that read content (`review input`, `review check`,
  `review pack`) never write to Purview.

### Not in the MVP

- Purview review sets, `addToReviewSet` and tagging back into Purview. Tagging back needs a
  review-set query that matches exactly the documents selected for a given tag; whether one exists
  is a live check.
- Files from SharePoint and OneDrive. Searches cover mailboxes only, so a data subject
  request through the tool covers mail and Teams messages, not documents, until sites are
  added to searches.

## A data subject request with these pieces

1. `case create`, one case per request.
2. `search create` over every mailbox, or over named mailboxes once #59 lands, with a query
   built from the person's identifiers.
3. `hold create`, if the case needs preservation. That is a separate decision for the case.
4. `estimate`, then `export create`.
5. `review input`, then review into a decisions file.
6. `review check`, then `review approve` by a person.
7. `review pack`, and the deliverable goes to the person who handles the request.
8. `hold release`, only after the person responsible for preservation authorizes it, then
   `case close`.

## Phases

Each is one pull request. A capability whose live check cannot be done is left out.

1. **Write lists, dependent steps and the attempt journal** in `safety.rs`, tested. Existing
   writes keep their single-send contract.
2. **`hold list` and `hold get`.** Live check:
   - policy identity and ownership fields;
   - `isEnabled`, `status` and `errors`;
   - both source shapes, paged;
   - failed reads.
3. **`hold create`**, mailboxes first, then `--site`, each gated separately on a test tenant.
   Live check:
   - the create response and a usable id;
   - the description round-trip;
   - a duplicate name;
   - the exact source requests;
   - distribution after the last addition;
   - a partial failure.
4. **`hold release`.** Live check:
   - the bodyless `DELETE` and its 204;
   - reads afterwards, and `case close`;
   - whether a conditional delete exists, and whether adding or removing a source invalidates
     its condition.

   What happens to content is recorded as Microsoft's guidance, apart from the HTTP
   behaviour observed.
5. **Touch ID approval.** Live check: a prompt from the signed binary, and a key only it
   releases. If it fails, adopt `entra`'s bundle.
6. **`review input` and `review check`.** Offline, with adversarial fixtures:
   - a substituted input, an input replaced together with its manifest, and a manifest that
     points at a different, genuine export in the same case;
   - an incomplete export: a missing part, and report rows with no item;
   - bad ranges;
   - duplicate keys.
7. **`review approve` and `review pack`.** Offline, with fixtures for a forged approval,
   Unicode redactions and leftover output.

## Open questions

- Whether a source can be added while the policy is `Pending`.
- Whether `DELETE` on a hold that is still distributing is refused by Graph.
- Whether `case close` should list the holds that block it, with the `hold release` commands
  to run.
