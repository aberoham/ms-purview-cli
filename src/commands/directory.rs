//! The directory lookup behind `--person` (`docs/SPEC.md` section 3.5):
//! a person's object id and `mail`, and, for a OneDrive, the URL in their
//! `mySite`. Each needs the delegated permission `User.Read.All`.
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
}

/// `$filter=mail eq '<address>'`, with a single quote doubled as OData
/// requires.
fn mail_filter(address: &str) -> String {
    format!("mail eq '{}'", address.replace('\'', "''"))
}

/// A directory read that failed, as a refusal naming `flag` only. A broken
/// sign-in stays itself, so the runner can tell it apart.
fn read_failed(error: PurviewError, flag: &str) -> PurviewError {
    if error.is_token_unavailable() {
        return error;
    }
    let (code, status) = error.metadata();
    let hint = if status == 403 {
        ": the sign-in needs the delegated permission User.Read.All; once the app registration \
         is granted it, run 'purview auth login' again"
    } else {
        ""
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

/// Finds the person `address` names, for the flag `flag` (such as
/// `--person #2`), and with `onedrive` their OneDrive URL.
pub async fn find_person(
    graph: &GraphClient,
    address: &str,
    flag: &str,
    onedrive: bool,
    log: &mut (dyn Write + Send),
) -> Result<Person> {
    let refused =
        |what: &str| PurviewError::SourceRefused(format!("{flag} {what}; nothing was sent"));
    let select = "id,userPrincipalName,mail";
    // Paging links must stay on the users collection, and only a row whose
    // `mail` is the address counts as a match.
    let by_mail: Vec<Value> = graph
        .list_bound(
            &ReadRoute::Users,
            &Query::new()
                .with(QueryKey::Filter, mail_filter(address))
                .with(QueryKey::Select, select),
            log,
        )
        .await
        .and_then(|listing| listing.complete())
        .map_err(|error| read_failed(error, flag))?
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
                    return Err(refused(
                        "matches no user in the directory by mail or sign-in name (an alias is \
                         not looked up)",
                    ))
                }
                Err(error) => return Err(read_failed(error, flag)),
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
                .map_err(|error| read_failed(error, flag))?;
            match record["mySite"]
                .as_str()
                .filter(|site| !site.trim().is_empty())
            {
                None => return Err(refused(
                    "names a user with no OneDrive (mySite is empty); leave out --with-onedrive \
                     or this person",
                )),
                Some(site) => Some(SiteUrl::from_graph(site).ok_or_else(|| {
                    refused("names a user whose OneDrive URL (mySite) is not of the allowed form")
                })?),
            }
        } else {
            None
        };
    Ok(Person { id, mail, onedrive })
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
