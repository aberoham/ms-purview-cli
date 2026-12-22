# Security policy

Do not report a vulnerability in a public issue.

## Reporting a vulnerability

Report security issues privately through GitHub on this repository: open the **Security** tab and select **Report a vulnerability**, or open a report directly at:

https://github.com/aberoham/ms-purview-cli/security/advisories/new

Include what is affected, the steps to reproduce the issue and the impact you expect. Fixes go into the latest release only.

## Do not send secrets or tenant data

Never include access tokens, refresh tokens, device codes, tenant or application (client) identifiers, real email addresses, case names, search queries or exported content in a vulnerability report. Replace identifiers with placeholders such as `<tenant-id>` and `<application-client-id>`, and use synthetic addresses under `contoso.example` or `fabrikam.example`.

## Protections in the current binary

- Tokens are kept only in the operating system's credential store (macOS Keychain, Windows Credential Manager or Linux kernel keyring). `config.json` and account files hold no secrets, and saving `config.json` refuses any value the redactor recognises.
- Everything `purview` prints passes through a redactor that removes tokens it has seen; JavaScript Object Notation (JSON) is redacted as a value before serialisation.
- Microsoft Graph requests, paging links included, go only to `https://graph.microsoft.com:443` below `/v1.0/`, with redirects disabled. The download token goes only to the one download origin named by each file, never with the Graph token, and a redirect to another origin is refused.
- The tool places a hold only through `hold create` and `hold source add`, on named sources (people's mailboxes and OneDrives, teams' group mailboxes, and sites); it releases a hold only through `hold release`, one hold policy per approved plan whose digest covers the hold as read, and never changes a hold's query or description or removes a single hold source, creates a review set only through `review-set create` and adds to one only through `review-set add`, exports one only through `review-set export`, never updates or deletes one, never deletes or reopens a case, and never adds custodians or non-custodial data sources. The only Purview writes are thirteen POST requests (create case, close case, create search, add an additional source to a search, estimate, export report, export result, create hold, add a user source to a hold, add a site source to a hold, create review set, add to review set, export review set) and one DELETE (release a hold policy), each sent once and only after its plan is approved: at a terminal the plan is shown and must be confirmed, `--yes` approves it without asking (for `hold release`, only with the plan's `--expect-digest`), and `--dry-run` shows it and sends nothing. A test (`tests/write_allow_list.rs`) fails the build if `PATCH` or `PUT` appears in the source, if `DELETE` appears anywhere but the production code of `src/routes.rs`, if a POST is built outside `GraphClient::send_write` and the identity platform's token and device-code client, or if the release's call is made anywhere but once in `GraphClient::send_write`.
- A public-data lint (`tests/fixture_lint.rs`) runs in continuous integration (CI) on every pull request and every push to `main` to keep real tenant identifiers, addresses, URLs and home-directory paths out of the repository.

## Verifying releases

Release archives are built by this repository's release workflow, listed in `checksums-sha256.txt` and backed by a build provenance attestation. macOS binaries are Developer ID signed and notarised; the Windows binary is not code-signed. Verification commands are in [docs/troubleshooting.md](docs/troubleshooting.md).
