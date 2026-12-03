# Authentication and permissions

`purview` signs in as a person, with delegated permissions, through an app
registration in that person's own tenant. It has no registration of its own and
no secret. This page covers what the registration needs, how to create it, how
sign-in works and where the tokens are kept.

Each claim about the service carries an evidence label, as in `docs/SPEC.md`:
**Observed** (seen in one tenant, recorded in `docs/api-notes.md`), **Docs**
(Microsoft Learn), **Derived** (follows from the other two) or **Assumption**
(not yet checked).

## Permissions and the Purview role

A sign-in gets two tokens from one refresh token:

| Token | Resource | Requested at sign-in | Also needed on the grant | Used for |
|---|---|---|---|---|
| Graph | Microsoft Graph | `eDiscovery.ReadWrite.All` (or `eDiscovery.Read.All` with `--read-only`), plus `offline_access`, `openid` and `profile` | `User.Read.All` (for `--person`) and `GroupMember.Read.All` (for `--team`) | every case, search and operation request, and directory lookups |
| Download | Purview eDiscovery app (`b26e684c-5068-4120-a679-64a5d2c909d9`) | `eDiscovery.Download.Read`, requested as `.default`, plus `offline_access` | none | downloading export and report files only |

`offline_access`, `openid` and `profile` supply the refresh token and the
account name. A Graph token cannot download an export: the download URL answers
401 (Observed).

Permissions are not enough on their own. The person signing in also needs a
Purview role: membership of the eDiscovery Manager or eDiscovery Administrator
subgroup of the eDiscovery Manager role group, assigned in the Microsoft Purview
portal under Settings, Role groups (Docs). The observed account was an
eDiscovery Administrator (Observed).

A read-only session (`--read-only`) refuses every write before any request is
sent. Whether the service would accept an action under `eDiscovery.Read.All` is
not known, and the tool does not try.

The token cannot say which kind of session it is: the identity platform grants
every permission consented for the app, whatever the sign-in asked for
(Observed). So `auth login` records the kind in the stored credential, as
`"access": "read-write"` or `"read-only"`, and the write commands go by that
record. `purview auth status` shows it: the JavaScript Object Notation (JSON)
output (`--json`) has the same `access` field, and when a read-only session's
Graph scope lists `eDiscovery.ReadWrite.All`, the text form adds a
`Session: read-only` line under the scope saying that the tool refuses every
write in this session.

Every write refuses with `ReadOnlySession` in three cases: a `--read-only`
sign-in; a credential that records no access (such as one stored by v0.1, which
can read and download as before until you run `purview auth login` again); or a
read-write credential whose stored Graph scope lacks `eDiscovery.ReadWrite.All`.
A refresh keeps the access record as it was. Each sign-in also gets a random id
that its refreshes keep: if you sign in again while another `purview` command
runs, that command stops at its next refresh rather than write its older
credential over the new one.

### Directory permissions

`search create --person` and `search source add` look each person up in the
directory: by `mail`, then as a sign-in name, and with `--with-onedrive` (or
`--onedrive`) the user's `mySite`, which is their OneDrive URL. These reads
need the delegated permission `User.Read.All` (Docs), and worked with the
tool's own token once the grant held it (Observed). Without it a directory read
answers 403, and the command refuses with `SourceRefused`, naming the
permission. No other command reads user records from the directory.

`search create --team` and `search source add --team` look each team up in
the directory: `GET /groups/{id}` for an object id, or `/groups` filtered by
`mail` for an address. They read five properties: `id`, `mail`,
`displayName`, `groupTypes` and `resourceProvisioningOptions`. These reads
use the delegated permission `GroupMember.Read.All`.

- **What the permission allows.** Microsoft describes it as "Read group
  memberships": the app may list groups, read basic group properties and
  read the membership of every group the signed-in user has access to. It
  needs administrator consent (Docs). It is delegated, so it reaches only
  what the signed-in account can already read.
- **What the tool reads with it.** Only the five properties above, of the
  groups named with `--team`. It never reads a member list, and no command
  lists groups.
- **Why a narrower permission is not enough.** The lookup needs no membership
  read. Microsoft's permission tables for reading a group list other delegated
  permissions too, among them `Group.ReadBasic.All` (Docs). With a token that
  held `Group.ReadBasic.All` alone, both group reads answered 200 with `id`,
  `mail`, `displayName` and `groupTypes`, but `resourceProvisioningOptions` was
  an empty list for a team that reads `Team` there under `GroupMember.Read.All`
  (Observed, `docs/api-notes.md`, "`Group.ReadBasic.All` for the team lookup").
  The tool needs that value to tell a team from another Microsoft 365 group, so
  it keeps `GroupMember.Read.All` (Derived). Reading `GET /teams/{id}` under
  `Team.ReadBasic.All` for the team check, beside `Group.ReadBasic.All` for the
  address, has not been tried.
- **Observed behaviour.** Both group reads, the `mail eq` filter without a
  `ConsistencyLevel` header and `Team` as a value of
  `resourceProvisioningOptions` worked with the tool's own token once the
  grant held the permission (Observed, `docs/api-notes.md`, "PR 7.1: `--team`
  with the tool's own build"). For a Microsoft 365 group that is not a team,
  the directory lookup completed and a dry run returned `SourceRefused` before
  any Purview write (Observed, `docs/api-notes.md`, "PR 7.1: acceptance
  leftovers").
- **Missing permission.** When the sign-in holds no permission that allows the
  group read, Graph answers 403, and the command refuses with `SourceRefused`,
  naming `GroupMember.Read.All`. `--person` does not need it.

#### How the setup script and sign-in handle directory permissions

`contrib/create-purview-app.sh` requests `User.Read.All` and
`GroupMember.Read.All` and adds both to each Graph grant, per user or once
under `CONSENT=tenant`. It also adds `eDiscovery.Read.All`, so that
`purview auth login --read-only` needs no further consent. With `READ_ONLY=1`
it omits both directory permissions and `eDiscovery.ReadWrite.All`, because
only write commands look people or teams up.

`auth login` asks for neither `User.Read.All` nor `GroupMember.Read.All`. The
token carries both anyway once the grant holds them, because the identity
platform grants every consented permission whatever the sign-in asked for
(Observed for both `User.Read.All` and `GroupMember.Read.All`: a sign-in that
asked only for `eDiscovery.ReadWrite.All` received each once the grant held it,
`docs/api-notes.md`). Asking for them at sign-in would send a user whose grant
lacks them to a consent prompt they may not be able to answer.

After an administrator adds a permission to a grant, each assigned user signs
in once more. The tool refuses a refresh whose permission set changed (Derived,
from that rule and the observation above; the refusal itself is not yet
observed live). Sign in again the way you signed in before: the refusal names
`purview auth login --read-only` for a read-only session and
`purview auth login` otherwise, since `purview auth login` alone records a
read-write one.

## Why an app registration of your own

The well-known public clients cannot get the download token (Observed):

- the Azure command-line interface's client fails with `AADSTS65002`, because a
  first-party app must be pre-authorised by the API's owner, and consent cannot
  do that;
- the Microsoft Graph Command Line Tools client gets the Graph token after
  consent, but fails with `AADSTS65001` for the eDiscovery app.

A public-client registration in your tenant, with both permissions consented,
gets both tokens (Observed).

## Create the app registration

The registration is a single-tenant public client with no credentials. Two ways
to make it follow. Both give the same result.

### With the setup script

`contrib/create-purview-app.sh` uses the Azure command-line interface (`az`). Sign
in to the target tenant first, as someone who can create applications and grant
admin consent (Cloud Application Administrator, Application Administrator or a
higher role):

```bash
az login --tenant <tenant-id>
TENANT_ID=<tenant-id> ASSIGN_USERS="alex@contoso.example" ./contrib/create-purview-app.sh
```

**It changes nothing unless you pass `--apply`.** Without it, the script makes
only read-only `az` calls and prints a plan:

- the target tenant, which must be the tenant `az` is signed in to;
- whether it will create an app or update the one `CLIENT_ID` names;
- the service principals it will create;
- the full `requiredResourceAccess`;
- each assignee, resolved to its object id and user principal name;
- who may sign in: `appRoleAssignmentRequired` and what it means, including
  the Global Administrator exception for a restricted app;
- the consent it will grant, by type and scope for each resource;
- every consent grant the app already holds on Graph and on the eDiscovery
  app, with its type, user and scopes, and a warning for each one that gives
  more than the plan asks for.

Read the plan, then run the same command with `--apply`. An unknown or extra
command-line argument exits 2; a bad variable or any other failure exits 1. The
script never prompts, so it also runs where there is no terminal.

With `--apply` it carries out the plan in this order: the eDiscovery app's
service principal, the application and its owner, the application's service
principal, assignment, then consent. Assignment comes before consent, so a run
that stops part way never leaves a consented app that everyone can use. It
follows these rules:

- **Each change is sent once.** Nothing is retried automatically.
- **Readiness is checked with reads.** After creating a service principal it
  reads it back every 5 seconds, for up to 60 seconds, before the next change.
- **An unclear result is read back.** If a change times out, is throttled, gets
  a server error or fails without a definite reason, the script reads back,
  names the step and stops with a non-zero exit. What it reads depends on the
  step. After a create it checks only whether the object exists: the
  application by its display name, a service principal by its application
  id. It does not check the new object's settings; the next run's plan
  shows them. After an application update it compares every field the
  update set: the API permissions, `isFallbackPublicClient` and the full
  list of redirect Uniform Resource Identifiers (URIs). After setting
  `appRoleAssignmentRequired` it reads that value. After an owner, assignment
  or grant it checks for that owner, that assignment, or a grant with every
  planned scope. It reports one of three results: found; not found by a
  successful read; or not checked, because the read failed too, with that
  read's error. It never reports a failed read as absence. Directory changes
  can take a few minutes to show, so after "not found" wait, then run the dry
  run again before `--apply`. Every step reads the current state first and
  skips what already matches.
- **A replaced list is read again first.** Just before an update that
  replaces the API permissions, the redirect URIs or a grant's scope, the
  script reads that value again. If it changed since the plan was made, the
  script sends nothing for it and stops. This narrows the window for a
  concurrent change by another administrator but does not close it: the
  script sends no version check with the update, and whether these Graph
  resources accept one is not established (Assumption).

Lists of owners, assignments and grants are read to their last page.

Without `CLIENT_ID`, the script refuses to create an app when one with the same
display name already exists, and lists its application id. Set `CLIENT_ID` to
that id to update it instead.

On an update it changes only what differs from the plan. It adds the redirect
URI without removing others, and adds the signed-in user as owner only when
the app has no owner at all, which is what an interrupted create leaves. It
refuses, before any change, a restricted setup on a registration that declares
app roles, because the default access role it assigns is valid only for an app
with none (Docs).

It never removes a consent grant or a scope; a grant it extends keeps its
existing scopes. The plan warns about each existing grant that gives more than
the plan asks for, and names its resource, type, user and id:

- **Extra scopes.** The warning lists the scopes the plan does not ask for. The
  script gives no command for these: narrow the grant by hand in the Entra
  admin center or with Graph, if that is wanted.
- **An audience outside the plan.** Examples are a tenant-wide grant, such as a
  tenant-wide `eDiscovery.ReadWrite.All` grant kept after a move to
  `CONSENT=principal` and `READ_ONLY=1`, and a per-user grant for a user no
  longer in `ASSIGN_USERS`. The dry run prints the `az rest` command that
  removes the grant.

The dry run gives no removal command while any assignee lookup is unresolved,
because the plan's users are then not known; it says that the grant's audience
could not be checked. `--apply` prints the same warnings but no commands,
because the run may change those grants. If there were warnings, it ends by
saying to run the dry run again to see the grants as they are now. With
`READ_ONLY=1`, the sign-in command the script prints ends with `--read-only`.

#### Variables

One of `ASSIGN_USERS` or `GROUP_OBJECT_ID` is required unless
`ALLOW_ALL_TENANT_USERS=1` is set. `ALLOW_ALL_TENANT_USERS=1` cannot be
combined with either.

| Variable | Meaning |
|---|---|
| `TENANT_ID` | Directory (tenant) id, as a globally unique identifier (GUID). Required |
| `CLIENT_ID` | Application (client) id (a GUID) of an existing registration to update |
| `APP_NAME` | Display name of a new registration: letters, digits, spaces and `( ) . _ -`, up to 120 characters. Default `Purview CLI (eDiscovery)` |
| `ASSIGN_USERS` | Space-separated user principal names or object ids to assign. Give a guest whose name holds `#` by object id. Required unless `GROUP_OBJECT_ID` or `ALLOW_ALL_TENANT_USERS=1` is set |
| `GROUP_OBJECT_ID` | A group's object id (a GUID) to assign. Needs `CONSENT=tenant`. Required unless `ASSIGN_USERS` or `ALLOW_ALL_TENANT_USERS=1` is set |
| `READ_ONLY=1` | Ask for `eDiscovery.Read.All` only, instead of `eDiscovery.ReadWrite.All`, `eDiscovery.Read.All` and both directory permissions |
| `CONSENT` | `principal` (default) or `tenant` |
| `ALLOW_ALL_TENANT_USERS=1` | Let every user in the tenant sign in. Needs `CONSENT=tenant` and neither `ASSIGN_USERS` nor `GROUP_OBJECT_ID` |

### By hand

These are the steps the script automates (`docs/SPEC.md` section 5.2):

1. **The eDiscovery app's service principal.** The tenant may not have one; the
   observed tenant did not (Observed). Create it:
   `az ad sp create --id b26e684c-5068-4120-a679-64a5d2c909d9`. It appears as
   `MicrosoftPurviewEDiscovery` and exposes the delegated, admin-consent scope
   `eDiscovery.Download.Read` (`c78f9c7e-bb5c-4125-b69a-5594d2f4ffc2`)
   (Observed).
2. **The application.**
   - Supported account types: this organisational directory only
     (`signInAudience: AzureADMyOrg`) (Observed).
   - Platform "Mobile and desktop applications" with the redirect URI
     `http://localhost/callback`, and "Allow public client flows" on
     (`isFallbackPublicClient: true`) (Observed).
   - No certificates or secrets (Observed).
   - API permissions, all delegated: Microsoft Graph `eDiscovery.ReadWrite.All`
     (`acb8f680-0834-4146-b69e-4ab1b39745ad`), `eDiscovery.Read.All`
     (`99201db3-7652-4d5a-809a-bdb94f85fe3c`), `User.Read.All` and `GroupMember.Read.All`, or
     `eDiscovery.Read.All` alone for a read-only registration, with
     `offline_access`, `openid` and `profile`; and, under "APIs my organization uses",
     `MicrosoftPurviewEDiscovery` `eDiscovery.Download.Read`.
     `eDiscovery.ReadWrite.All`, `User.Read.All`, `GroupMember.Read.All` and
     the eDiscovery scope are Observed. The id of `eDiscovery.Read.All` is
     Observed, and a read-only sign-in received it alongside
     `eDiscovery.ReadWrite.All` (Observed); a registration holding
     `eDiscovery.Read.All` alone has not been observed (Assumption).
     Listing the OpenID Connect scopes here is an Assumption too, because the
     observed registration had them only on its consent grant.
   - Add yourself, or whoever maintains it, as an owner. Creating an
     application through Graph does not add the caller as owner (Observed).
3. **The application's service principal** (its enterprise application), with
   "Assignment required" on (`appRoleAssignmentRequired: true`). Assign each
   user with the default role (Observed).
4. **Consent**, one of the choices below. The portal's "Grant admin consent"
   button creates a tenant-wide grant (`AllPrincipals`; Docs, not observed). A
   per-user grant (`Principal`) is created through Microsoft Graph
   `POST /oauth2PermissionGrants` (Docs), which `contrib/create-purview-app.sh`
   automates.

## Consent choices

- **Per user (`CONSENT=principal`, the default).** One `oauth2PermissionGrant`
  per resource for each assigned user, with `consentType: Principal`: Graph
  with `eDiscovery.ReadWrite.All eDiscovery.Read.All User.Read.All GroupMember.Read.All
  offline_access openid profile`, and the eDiscovery app with
  `eDiscovery.Download.Read`. In the observed per-user setup, sign-in showed
  no consent prompt (Observed). A per-user grant names a
  user, not a group (Docs), so this choice cannot be used with
  `GROUP_OBJECT_ID`.
- **Tenant-wide (`CONSENT=tenant`).** One grant per resource with
  `consentType: AllPrincipals`. With "Assignment required" on, a user who is not
  assigned can neither sign in nor get a token, except a Global Administrator
  (Docs; not observed). This is the choice for a group
  assignment.
- **Every user (`ALLOW_ALL_TENANT_USERS=1` with `CONSENT=tenant`).** Assignment
  is not required, so every user in the tenant can sign in through the app
  (Docs). Purview roles still decide what each person can see (Docs), but use
  this only when that is the intent.

Without consent for the eDiscovery app, sign-in still succeeds with a warning,
and download commands fail with `DownloadNotConsented` until consent is granted
and `purview auth refresh` succeeds.

## Sign in

```bash
purview auth login --client-id <application-client-id> --tenant-id <tenant-id>
```

`PURVIEW_CLIENT_ID` and `PURVIEW_TENANT_ID` can stand in for the two flags.
Both ids must be GUIDs. `common` and `organizations` are refused, because a
single-tenant registration accepts sign-in only through its own tenant
(Docs). The registration is saved with the account, so a
later sign-in needs neither.

`--no-input` refuses `auth login` before any request, because sign-in needs a
person at a browser.

### Device code (the default)

`auth login` prints an address and a code on stderr. Open the address in any
browser, on any device, and enter the code. The command waits until sign-in
finishes or the code expires.

### Browser (`--browser`)

`auth login --browser` uses the authorisation code flow with Proof Key for Code
Exchange (PKCE, RFC 7636) on a loopback redirect:

1. It starts a listener on `127.0.0.1` on a port the system picks, and on `::1`
   on the same port when it can, because a browser may try `localhost` over
   Internet Protocol version 6 (IPv6) first. If another program holds that port
   on `::1`, it picks another port. It opens the sign-in page in the default
   browser, through `open` on macOS, the URL handler on Windows or `xdg-open`
   elsewhere, with none of the command's output streams, so nothing the browser
   prints reaches the command's output. It also prints the address on stderr,
   in case the browser does not open.
2. After sign-in, the identity platform sends the browser to
   `http://localhost:<port>/callback` with an authorisation code. The listener
   accepts only an answer that carries the random `state` of this sign-in.
   Any other complete request gets an error page; a connection that sends no
   complete request within 10 seconds, or that arrives while 16 others are
   being served, is closed without one. Either way it keeps waiting. Connections
   are served side by side, so one the browser opens and never uses holds
   nothing up.
3. It redeems the code with the PKCE verifier, which never left the process,
   then redeems the refresh token for the download token, as the device-code
   flow does.

The browser must run on the same computer, because the redirect goes to the
loopback address. The tool cannot choose a browser profile: if the default
one is signed in to another account, open the printed address in the right
profile instead. Either tab can finish the sign-in. An account that is not
assigned to the app gets `AADSTS50105` (Observed). Over a remote shell, use the
device code. The command waits up to 15 minutes. The page asks which account to
use (`prompt=select_account`).

The registration lists `http://localhost/callback` without a port. The identity
platform ignores the port when it compares a loopback redirect with the
registration (Docs), so any port the listener gets is accepted. The redirect
uses `localhost`, not the `127.0.0.1` that Microsoft recommends, because the
observed registration lists `localhost`, and a `127.0.0.1` redirect would need
its own entry, which the portal cannot add (Docs). An IPv6 literal (`[::1]`)
cannot be registered (Docs). The observed registration accepted a redirect with
a port (Observed, `docs/api-notes.md`).

### Choosing the account

With `--account` (or `PURVIEW_ACCOUNT`) naming a stored account, the sign-in
must return that account's recorded tenant and object ids; otherwise the
returned account name or user principal name must equal the name given,
ignoring case. On a mismatch nothing is stored.

The first account signed in when no stored account is the default becomes the
default account. Logging out the default account moves the default to another
stored account, if one remains. No command changes the default account
directly; pass `--account` (or set `PURVIEW_ACCOUNT`) to use another stored
account.

## Token storage

The operating system's credential store is the only place a token is kept:
the macOS keychain, the Windows Credential Manager or the Linux kernel keyring.
On Linux, the kernel keyring is held in memory, so a reboot clears it and you
sign in again after each reboot. Each account has one entry, under the service
`purview` and the key `purview:token:<email>`, holding JSON with the refresh
token, both access tokens, the principal's tenant and object ids, the app
registration that issued them, the session's access mode (`access`) and the
sign-in id (`sign_in`) (`docs/SPEC.md` section 5.1).

Account metadata (`accounts/<email>.json`) and `config.json` live in the
configuration directory, `purview` under the platform's configuration
directory, or `PURVIEW_CONFIG_DIR`. They hold no secret: saving refuses a value
that looks like one. On macOS and Linux the files are mode 0600 and the
directories 0700. On Windows they rely on the profile directory's default
access control list. Links (on Windows, any reparse point) are refused.

`purview auth logout --account <email>` removes the credential and the account
file. `purview auth list` shows the stored accounts and marks the default.

## Refresh

`purview auth refresh` redeems the stored refresh token twice: for Graph, with
the scopes already stored, then for the download token. Each result is stored
before the next step. It never adds or removes a scope, and refuses a Graph
response whose permissions differ from the stored set. Sign in again with
`auth login`, with or without `--read-only`, to change them.

Every refresh uses the app registration recorded in the credential, never the
one in `config.json` or the account file. If those disagree, a sign-in stopped
part way, and `auth refresh` asks you to sign in again rather than guess.

## `AADSTS65001` and `AADSTS65002`

- **`AADSTS65001`** (consent required) on the download redemption means the app
  has no consent for `eDiscovery.Download.Read` (Observed with another client).
  `auth login` warns and stores the Graph token; `auth refresh` fails with
  `DownloadNotConsented`. Grant the consent (run the script again, or grant
  admin consent in the Microsoft Entra admin center), then run
  `purview auth refresh`.
- **`AADSTS65002`** means the client is a first-party Microsoft app that the
  eDiscovery API has not pre-authorised. Consent cannot fix it (Observed). Use
  your own registration.

## Sign-in environment variables

These five variables cover sign-in, account selection and configuration
location. See `man purview` (ENVIRONMENT) for the other `PURVIEW_*` variables.

| Variable | Meaning |
|---|---|
| `PURVIEW_CLIENT_ID` | Default for `auth login --client-id` |
| `PURVIEW_TENANT_ID` | Default for `auth login --tenant-id` |
| `PURVIEW_ACCOUNT` | Default for `--account` |
| `PURVIEW_NO_INPUT` | Default for `--no-input` |
| `PURVIEW_CONFIG_DIR` | Configuration directory, instead of the platform default |

An empty variable counts as unset. A variable that stands for a switch, such as
`PURVIEW_NO_INPUT`, takes only `true` or `false`; any other value is an argument error.

## Microsoft references

- Authorisation code flow: https://learn.microsoft.com/entra/identity-platform/v2-oauth2-auth-code-flow
- Device code flow: https://learn.microsoft.com/entra/identity-platform/v2-oauth2-device-code
- Redirect URI rules, including loopback ports: https://learn.microsoft.com/entra/identity-platform/reply-url
- Restrict an app to a set of users: https://learn.microsoft.com/entra/identity-platform/howto-restrict-your-app-to-a-set-of-users
- `oauth2PermissionGrant`: https://learn.microsoft.com/graph/api/resources/oauth2permissiongrant
- eDiscovery permissions in Microsoft Purview: https://learn.microsoft.com/purview/edisc-permissions
