//! The directory lookup behind `--person` (`docs/SPEC.md` section 3.5):
//! a person's object id, `mail` and names, and, for a OneDrive, the URL in
//! their `mySite`. Each needs the delegated permission `User.Read.All`.
//!
//! An address is looked up by `mail` first, then as a sign-in name: `GET
//! /users/{address}` answers 404 for a primary address that is not the
//! sign-in name, and the `mail` filter finds it (Observed, 1 December
//! 2026). An alias (`proxyAddresses`) is not looked up. Messages name the
//! flag and its position, never the address, and never repeat Graph's
//! error text, which can hold it.

use std::io::Write;

use serde_json::Value;

use crate::error::{PurviewError, Result};
use crate::graph::GraphClient;
use crate::routes::{DirectoryKey, Query, QueryKey, ReadRoute};
use crate::sources::{mail_address, object_id, SiteUrl};

/// A person found in the directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    /// The directory object id, lower case.
    pub id: String,
    /// The user's `mail`, which a mailbox source is added by.
    pub mail: String,
    /// Their OneDrive, when it was asked for.
    pub onedrive: Option<SiteUrl>,
    /// Their `displayName`, `givenName` and `surname`, each that is not
    /// blank, and the given name and surname together, for the own-name
    /// warning of `search create`, which never shows them.
    pub names: Vec<String>,
}

/// `$filter=mail eq '<address>'`, with a single quote doubled as OData
/// requires.
fn mail_filter(address: &str) -> String {
    format!("mail eq '{}'", address.replace('\'', "''"))
}

/// A directory read that failed, as a refusal naming `flag` only. A broken
/// sign-in stays itself, so the runner can tell it apart.
fn read_failed(error: PurviewError, flag: &str, permission: &str) -> PurviewError {
    if error.is_token_unavailable() {
        return error;
    }
    let (code, status) = error.metadata();
    // Graph's code is shown only when it is a plain identifier, such as
    // `Authorization_RequestDenied`: any other text could hold an address.
    let code = if crate::error::is_plain_code(code) {
        code
    } else {
        "GraphError"
    };
    let hint = if status == 403 {
        format!(
            ": the sign-in needs the delegated permission {permission}; once the app registration \
         is granted it, run 'purview auth login' again"
        )
    } else {
        String::new()
    };
    PurviewError::SourceRefused(format!(
        "the directory read for {flag} failed ({code}{}){hint}; nothing was sent",
        if status == 0 {
            String::new()
        } else {
            format!(", HTTP {status}")
        }
    ))
}

/// The refusal of an address that names no user. The lookup does not
/// filter on `accountEnabled`, so a disabled user whose record still has a
/// mail address is found like any other (Derived, from the code). Once the
/// account is deleted, a mailbox kept by a hold is an inactive mailbox (Docs):
/// estimates over one added as a source found no item and listed no
/// Locations row (Observed), so the tool cannot search it (Derived, #78).
const NOT_FOUND: &str = "matches no user in the directory by mail or sign-in name (an alias is \
     not looked up). A person who has left and whose account was deleted cannot be named here: \
     search their inactive mailbox in the Purview portal";

/// The refusal of an address that names no user, for a hold: an inactive
/// mailbox cannot be named here, and a hold on one is placed in the
/// Purview portal (`docs/SPEC.md` section 3.5, `hold create`).
const NOT_FOUND_FOR_HOLD: &str = "matches no user in the directory by mail or sign-in name (an \
     alias is not looked up). A person who has left and whose account was deleted cannot be \
     named here: a hold on their inactive mailbox is placed in the Purview portal";

/// What `find_person` reads beyond the user's id and mail.
#[derive(Debug, Clone, Copy, Default)]
pub struct PersonReads {
    /// Their OneDrive URL.
    pub onedrive: bool,
    /// Their names, for `search create`'s own-name warning alone, so that
    /// no other command reads them.
    pub names: bool,
    /// The lookup is for a hold, whose refusal of an address that names
    /// no user speaks of holds.
    pub hold: bool,
}

/// Finds the person `address` names, for the flag `flag` (such as
/// `--person #2`), with what `reads` asks for.
pub async fn find_person(
    graph: &GraphClient,
    address: &str,
    flag: &str,
    reads: PersonReads,
    log: &mut (dyn Write + Send),
) -> Result<Person> {
    let onedrive = reads.onedrive;
    let refused =
        |what: &str| PurviewError::SourceRefused(format!("{flag} {what}; nothing was sent"));
    let select = if reads.names {
        "id,userPrincipalName,mail,displayName,givenName,surname"
    } else {
        "id,userPrincipalName,mail"
    };
    // Paging links must stay on the users collection, and only a row whose
    // `mail` is the address counts as a match.
    let by_mail: Vec<Value> = graph
        .list(
            &ReadRoute::Users,
            &Query::new()
                .with(QueryKey::Filter, mail_filter(address))
                .with(QueryKey::Select, select),
            log,
        )
        .await
        .and_then(|listing| listing.complete())
        .map_err(|error| read_failed(error, flag, "User.Read.All"))?
        .into_iter()
        .filter(|user| {
            user["mail"]
                .as_str()
                .is_some_and(|mail| mail.trim().eq_ignore_ascii_case(address))
        })
        .collect();
    let user = match by_mail.len() {
        1 => by_mail.into_iter().next().unwrap_or(Value::Null),
        0 => {
            let key =
                DirectoryKey::parse(address).ok_or_else(|| refused("is not a full address"))?;
            match graph
                .get(
                    &ReadRoute::User(key),
                    &Query::new().with(QueryKey::Select, select),
                    log,
                )
                .await
            {
                Ok(user) => user,
                Err(error) if !error.is_token_unavailable() && error.metadata().1 == 404 => {
                    return Err(refused(if reads.hold {
                        NOT_FOUND_FOR_HOLD
                    } else {
                        NOT_FOUND
                    }))
                }
                Err(error) => return Err(read_failed(error, flag, "User.Read.All")),
            }
        }
        many => {
            return Err(refused(&format!(
                "matches {many} users in the directory by mail; give an address that names one"
            )))
        }
    };
    let id = user["id"]
        .as_str()
        .and_then(object_id)
        .ok_or_else(|| refused("names a user whose directory record has no valid id"))?;
    let mail = user["mail"]
        .as_str()
        .and_then(mail_address)
        .ok_or_else(|| {
            refused("names a user with no mail address, so there is no mailbox to add")
        })?;
    let onedrive =
        if onedrive {
            let key = DirectoryKey::parse(&id).ok_or_else(|| refused("has no valid id"))?;
            let record = graph
                .get(
                    &ReadRoute::User(key),
                    &Query::new().with(QueryKey::Select, "id,mySite"),
                    log,
                )
                .await
                .map_err(|error| read_failed(error, flag, "User.Read.All"))?;
            if record["id"].as_str().and_then(object_id).as_deref() != Some(id.as_str()) {
                return Err(refused(
                    "names a user whose OneDrive read answered with another id",
                ));
            }
            match record["mySite"]
                .as_str()
                .filter(|site| !site.trim().is_empty())
            {
                None => return Err(refused(
                    "names a user with no OneDrive (mySite is empty); leave out --with-onedrive \
                     or this person",
                )),
                // A OneDrive is `/personal/<name>` below its host (Observed
                // on one user's mySite); any other site, such as the host's
                // root, is refused.
                Some(site) => Some(
                    SiteUrl::from_graph(site)
                        .filter(SiteUrl::is_onedrive)
                        .ok_or_else(|| {
                            refused(
                                "names a user whose OneDrive URL (mySite) is not of the allowed \
                                 form (https://<host>/personal/<name>, with the characters a \
                                 --site may hold)",
                            )
                        })?,
                ),
            }
        } else {
            None
        };
    let name = |key: &str| {
        user[key]
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
    };
    let fields: &[&str] = if reads.names {
        &["displayName", "givenName", "surname"]
    } else {
        &[]
    };
    let mut names: Vec<String> = fields
        .iter()
        .copied()
        .filter_map(name)
        .map(str::to_owned)
        .collect();
    if let (true, Some(given), Some(surname)) = (reads.names, name("givenName"), name("surname")) {
        names.push(format!("{given} {surname}"));
    }
    Ok(Person {
        id,
        mail,
        onedrive,
        names,
    })
}

/// A team and its group mailbox from the directory.
#[derive(Debug, Clone)]
pub struct Team {
    pub id: String,
    pub mail: String,
    pub display_name: Option<String>,
}

/// Groups support a mail equality filter and identify a team with the
/// Team provisioning option (Docs).
pub async fn find_team(
    graph: &GraphClient,
    value: &str,
    flag: &str,
    log: &mut (dyn Write + Send),
) -> Result<Team> {
    let refused =
        |why: &str| PurviewError::SourceRefused(format!("{flag} {why}; nothing was sent"));
    let failed = |error: PurviewError| {
        if error.graph_status() == Some(404) {
            refused("matches no group in the directory")
        } else {
            read_failed(error, flag, "GroupMember.Read.All")
        }
    };
    let query = Query::new().with(
        QueryKey::Select,
        "id,mail,displayName,groupTypes,resourceProvisioningOptions",
    );
    let key_id = object_id(value);
    let group = if let Some(id) = &key_id {
        let key = DirectoryKey::parse(id).ok_or_else(|| refused("is not a group id"))?;
        graph
            .get(&ReadRoute::Group(key), &query, log)
            .await
            .map_err(failed)?
    } else {
        let rows = graph
            .list(
                &ReadRoute::Groups,
                &query.with(QueryKey::Filter, mail_filter(value)),
                log,
            )
            .await
            .and_then(|listing| listing.complete())
            .map_err(failed)?;
        let mut matches = rows.into_iter().filter(|row| {
            row["mail"]
                .as_str()
                .is_some_and(|mail| mail.eq_ignore_ascii_case(value))
        });
        let group = matches
            .next()
            .ok_or_else(|| refused("matches no group in the directory"))?;
        if matches.next().is_some() {
            return Err(refused("matches more than one group in the directory"));
        }
        group
    };
    let id = group["id"]
        .as_str()
        .and_then(object_id)
        .ok_or_else(|| refused("names a group with no valid id"))?;
    if key_id.is_some_and(|wanted| wanted != id) {
        return Err(refused("does not match the returned group id"));
    }
    let mail = group["mail"]
        .as_str()
        .and_then(mail_address)
        .ok_or_else(|| refused("names a group with no valid mail address"))?;
    let contains = |field: &str, value: &str| {
        group[field]
            .as_array()
            .is_some_and(|values| values.iter().any(|item| item.as_str() == Some(value)))
    };
    if !contains("groupTypes", "Unified") {
        return Err(refused("does not name a Microsoft 365 group"));
    }
    if !contains("resourceProvisioningOptions", "Team") {
        return Err(refused("names a Microsoft 365 group that is not a team"));
    }
    Ok(Team {
        id,
        mail,
        display_name: group["displayName"].as_str().map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_quote_in_the_address_is_doubled() {
        assert_eq!(
            super::mail_filter("o'brien@contoso.example"),
            "mail eq 'o''brien@contoso.example'"
        );
    }
}
