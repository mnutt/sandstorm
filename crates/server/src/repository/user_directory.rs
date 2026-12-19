//! Admin-only identity projections. The server joins credentials before filtering
//! and sorting, returning one bounded page and counts from the same read.
use super::{
    account_settings::credential_ids,
    error::storage_error,
    grain_policy::organization_domains,
    presentation::{at, date, regex_literal, string, truth},
    Error, ManagedUser, Repository,
};
use crate::{
    read_model::AccountEmail,
    shell_capnp::{user_directory::Sort, DirectAccess},
};
use mongodb::{
    bson::{doc, Bson, Document},
    ClientSession,
};
use std::collections::HashMap;

pub(crate) struct Identity {
    pub id: String,
    pub service: String,
    pub name: String,
    pub emails: Vec<AccountEmail>,
    pub created: String,
    pub last_active: String,
    pub login: bool,
    pub organization: bool,
}

pub(crate) struct DirectoryOptions {
    pub sort: Sort,
    pub descending: bool,
    pub roles: [bool; 3], // administrator, member, visitor
}

impl Default for DirectoryOptions {
    fn default() -> Self {
        Self {
            sort: Sort::Id,
            descending: false,
            roles: [true; 3],
        }
    }
}

pub(crate) struct DirectoryPage {
    pub users: Vec<ManagedUser>,
    pub next: String,
    pub counts: [u32; 3],
}

fn exists(path: &str) -> Document {
    doc! {"$ne":[{"$type":path},"missing"]}
}

// Mirror presentation::truth for provider fields, including legacy empty values.
fn service_present(provider: &str) -> Document {
    let path = format!("$services.{provider}");
    doc! {"$not":[{"$in":[{"$ifNull":[path,null]},[null,false,0,"",f64::NAN]]}]}
}

fn org_test(membership: &Document) -> Bson {
    let enabled = |name: &str| truth(at(membership, &format!("{name}.enabled")));
    let mut providers: Vec<_> = ["ldap", "oidc", "saml"]
        .into_iter()
        .filter(|name| enabled(name))
        .map(service_present)
        .collect();
    let google = string(membership, "google.domain");
    if enabled("google") && !google.is_empty() {
        providers.push(doc! {"$eq":[{"$toLower":"$services.google.hd"},{"$literal":google}]});
    }
    let other = doc! {"$or":providers};

    // As in credential_in_organization, an enabled email rule decides the
    // result for an email credential even when another service is present.
    let domains = string(membership, "emailToken.domain");
    if !enabled("emailToken") || domains.is_empty() {
        return Bson::Document(other);
    }
    let patterns = organization_domains(&domains)
        .map(|domain| {
            if let Some(suffix) = domain.strip_prefix("*.") {
                format!(r".*\.{}", regex_literal(suffix))
            } else {
                regex_literal(domain)
            }
        })
        .collect::<Vec<_>>();
    let domain = doc! {"$arrayElemAt":[{"$split":[{"$toLower":"$services.email.email"},"@"]},-1]};
    let matches = doc! {"$regexMatch":{"input":domain,
    "regex":{"$literal":format!(r"\A(?:{})\z", patterns.join("|"))}}};
    Bson::Document(doc! {"$cond":[service_present("email"),matches,other]})
}

// Select only the fields that the UI can display. Never materialize provider
// secrets, resume tokens, or unrelated LDAP attributes in an account response.
fn credential_pipeline(membership: &Document, ldap: &str) -> Vec<Document> {
    let providers = [
        ("github", "$services.github.username"),
        ("google", "$services.google.email"),
        ("oidc", "$services.oidc.id"),
        ("email", "$services.email.email"),
        ("dev", "$services.dev.name"),
        ("demo", ""),
        ("ldap", "$services.ldap.username"),
        ("saml", "$services.saml.id"),
    ];
    let services = providers
        .iter()
        .map(|(service, _)| doc! {"case":exists(&format!("$services.{service}")),"then":*service})
        .collect::<Vec<_>>();
    let names = providers.iter().map(|(service,field)| {
        let name = match *service {
            "saml" => Bson::Document(doc! {"$ifNull":["$services.saml.nameID",field.to_string()]}),
            "demo" => Bson::Document(doc! {"$concat":["demo on ",{"$dateToString":{"format":"%Y-%m-%d","date":"$createdAt","onNull":"unknown date"}}]}),
            _ => Bson::String(field.to_string()),
        };
        doc! {"case":exists(&format!("$services.{service}")),"then":name}
    }).collect::<Vec<_>>();
    let github = doc! {"$map":{"input":{"$filter":{"input":{"$ifNull":["$services.github.emails",[]]},"as":"e","cond":{"$eq":["$$e.verified",true]}}},"as":"e","in":"$$e.email"}};
    let addresses = doc! {"$switch":{"branches":[
        {"case":{"$eq":["$services.google.verified_email",true]},"then":["$services.google.email"]},
        {"case":{"$eq":["$services.oidc.email_verified",true]},"then":["$services.oidc.email"]},
        {"case":exists("$services.email"),"then":["$services.email.email"]},
        {"case":exists("$services.github"),"then":github},
        {"case":exists("$services.ldap"),"then":[{"$getField":{"field":{"$literal":ldap},"input":"$services.ldap.rawAttrs"}}]},
        {"case":exists("$services.saml"),"then":["$services.saml.email"]}
    ],"default":[]}};
    vec![
        doc! {"$project":{"createdAt":1,"lastActive":1,"unverifiedEmail":1,"organization":org_test(membership),
        "service":{"$switch":{"branches":services,"default":""}},"name":{"$switch":{"branches":names,"default":""}},
        "verified":{"$filter":{"input":addresses,"as":"e","cond":{"$and":[{"$eq":[{"$type":"$$e"},"string"]},{"$ne":["$$e",""]}]}}},
        "position":{"$indexOfArray":["$$refs","$_id"]}}},
        doc! {"$sort":{"position":1}},
    ]
}

struct DirectoryPipeline {
    accounts: Vec<Document>,
    identities: Vec<Document>,
}

impl Repository {
    async fn directory_pipeline(
        &self,
        filter: Document,
        tx: &mut ClientSession,
    ) -> Result<DirectoryPipeline, Error> {
        let membership = self
            .policy_setting(&mut *tx, "organizationMembership")
            .await?;
        let empty = Document::new();
        let membership = membership
            .as_ref()
            .and_then(Bson::as_document)
            .unwrap_or(&empty);
        let ldap = self.policy_setting(tx, "ldapEmailField").await?;
        let ldap = ldap.as_ref().and_then(Bson::as_str).unwrap_or("mail");
        let mut accounts = vec![
            doc! {"$match":filter},
            doc! {"$project":{"profile.name":1,"profile.handle":1,"profile.picture":1,"profile.identicon":1,"isAdmin":1,"signupKey":1,"expires":1,
            "suspended":1,"primaryEmail":1,"createdAt":1,"lastActive":1,"loginCredentials.id":1,"nonloginCredentials.id":1}},
        ];
        let invited = doc! {"$or":[self.allow_uninvited,exists("$expires"),
        {"$not":[{"$in":[{"$ifNull":["$signupKey",false]},[false,"",0]]}]}]};
        let mut member = Bson::Document(invited.clone());
        // Most installations can count and filter roles from account fields alone.
        // If membership rules are configured, check only login credentials of
        // accounts whose role actually depends on them, returning at most one ID.
        if !self.allow_uninvited
            && membership
                .values()
                .filter_map(Bson::as_document)
                .any(|v| truth(v.get("enabled")))
        {
            accounts.push(
                doc! {"$set":{"orgRefs":{"$cond":[{"$or":["$isAdmin",invited.clone()]},[],
                {"$ifNull":["$loginCredentials.id",[]]}]}}},
            );
            accounts.push(doc! {"$lookup":{"from":"users","localField":"orgRefs","foreignField":"_id","as":"org",
                "pipeline":[{"$match":{"$expr":org_test(membership)}},{"$limit":1},{"$project":{"_id":1}}]}});
            member = Bson::Document(doc! {"$or":[invited,{"$gt":[{"$size":"$org"},0]}]});
        }
        accounts.push(doc! {"$set":{"role":{"$switch":{"branches":[
        {"case":{"$eq":["$isAdmin",true]},"then":0},{"case":member,"then":1}],"default":2}}}});
        let identities = vec![
            doc! {"$set":{"refs":{"$concatArrays":[{"$ifNull":["$loginCredentials.id",[]]},{"$ifNull":["$nonloginCredentials.id",[]]}]}}},
            doc! {"$lookup":{"from":"users","localField":"refs","foreignField":"_id","let":{"refs":"$refs"},
            "pipeline":credential_pipeline(membership,ldap),"as":"identities"}},
            doc! {"$set":{"lastActive":{"$ifNull":["$lastActive",{"$arrayElemAt":["$identities.lastActive",0]}]}}},
        ];
        Ok(DirectoryPipeline {
            accounts,
            identities,
        })
    }

    fn directory_user(&self, row: &Document, admin: &str) -> ManagedUser {
        let mut user = self.managed_user(row, admin);
        let identities: HashMap<_, _> = row
            .get_array("identities")
            .into_iter()
            .flatten()
            .filter_map(|v| {
                let value = v.as_document()?;
                Some((value.get_str("_id").ok()?, value))
            })
            .collect();
        let primary = string(row, "primaryEmail");
        let empty = Document::new();
        for (field, login) in [("loginCredentials", true), ("nonloginCredentials", false)] {
            for id in credential_ids(row, field) {
                let identity = identities.get(id.as_str()).copied().unwrap_or(&empty);
                let mut emails = Vec::new();
                for email in identity
                    .get_array("verified")
                    .into_iter()
                    .flatten()
                    .filter_map(Bson::as_str)
                {
                    if !emails.iter().any(|e: &AccountEmail| e.email == email) {
                        emails.push(AccountEmail {
                            email: email.into(),
                            verified: true,
                            primary: primary == email,
                        });
                    }
                }
                let unverified = string(identity, "unverifiedEmail");
                if !unverified.is_empty() && !emails.iter().any(|e| e.email == unverified) {
                    emails.push(AccountEmail {
                        primary: primary == unverified,
                        email: unverified,
                        verified: false,
                    });
                }
                user.identities.push(Identity {
                    id,
                    login,
                    emails,
                    name: string(identity, "name"),
                    service: string(identity, "service"),
                    created: date(identity.get("createdAt")),
                    last_active: date(identity.get("lastActive")),
                    organization: truth(identity.get("organization")),
                });
            }
        }
        user.effective_access = match row.get_i32("role") {
            Ok(0) => DirectAccess::Administrator,
            Ok(1) => DirectAccess::Member,
            _ => DirectAccess::None,
        };
        user
    }

    pub(super) async fn directory_detail(
        &self,
        id: &str,
        admin: &str,
        tx: &mut ClientSession,
    ) -> Result<ManagedUser, Error> {
        let mut pipeline = self
            .directory_pipeline(doc! {"_id":id,"type":"account"}, tx)
            .await?;
        pipeline.accounts.extend(pipeline.identities);
        let mut cursor = self
            .db
            .collection::<Document>("users")
            .aggregate(pipeline.accounts)
            .session(&mut *tx)
            .await
            .map_err(storage_error("directory.detail"))?;
        let row = cursor
            .next(tx)
            .await
            .transpose()
            .map_err(storage_error("directory.detail"))?
            .ok_or(Error::Invalid("Account no longer exists."))?;
        Ok(self.directory_user(&row, admin))
    }

    pub(crate) async fn read_user(&self, token: &str, id: &str) -> Result<ManagedUser, Error> {
        let admin = self.admin_id(token).await?;
        let mut tx = self
            .db
            .client()
            .start_session()
            .snapshot(true)
            .await
            .map_err(storage_error("directory.read"))?;
        let row = self.directory_detail(id, &admin, &mut tx).await?;
        self.admin_id(token).await?;
        Ok(row)
    }

    pub(crate) async fn user_directory(
        &self,
        token: &str,
        search: &str,
        after: &str,
        opts: DirectoryOptions,
    ) -> Result<DirectoryPage, Error> {
        const PAGE: usize = 50;
        let admin = self.admin_id(token).await?;
        let mut tx = self
            .db
            .client()
            .start_session()
            .snapshot(true)
            .await
            .map_err(storage_error("directory.read"))?;
        let mut pipeline = self
            .directory_pipeline(doc! {"type":"account"}, &mut tx)
            .await?;
        let roles = opts
            .roles
            .into_iter()
            .enumerate()
            .filter_map(|(i, on)| on.then_some(i as i32))
            .collect::<Vec<_>>();
        let mut page = Vec::new();
        if roles.len() != 3 {
            page.push(doc! {"$match":{"role":{"$in":roles}}});
        }
        let direction = if opts.descending { -1 } else { 1 };
        let cmp = if opts.descending { "$lt" } else { "$gt" };
        let searching = !search.trim().is_empty();
        if opts.sort == Sort::LastActive {
            if searching {
                page.append(&mut pipeline.identities);
            } else {
                // Most accounts carry their own activity time. Only accounts
                // missing it need a date from a credential before pagination.
                page.extend([
                    doc! {"$set":{"activityRefs":{"$cond":[{"$eq":[{"$type":"$lastActive"},"date"]},[],
                        {"$concatArrays":[{"$ifNull":["$loginCredentials.id",[]]},{"$ifNull":["$nonloginCredentials.id",[]]}]}]}}},
                    doc! {"$lookup":{"from":"users","localField":"activityRefs","foreignField":"_id",
                        "let":{"refs":"$activityRefs"},"pipeline":[{"$match":{"lastActive":{"$type":"date"}}},
                        {"$project":{"lastActive":1,"position":{"$indexOfArray":["$$refs","$_id"]}}},
                        {"$sort":{"position":1}},{"$limit":1}],"as":"activity"}},
                    doc! {"$set":{"lastActive":{"$ifNull":["$lastActive",{"$arrayElemAt":["$activity.lastActive",0]}]}}},
                ]);
            }
        }
        let sort_stage = match opts.sort {
            Sort::Id => {
                if !after.is_empty() {
                    page.push(doc! {"$match":{"_id":{cmp:after}}});
                }
                doc! {"$sort":{"_id":direction}}
            }
            sort => {
                let path = if sort == Sort::Created {
                    "$createdAt"
                } else {
                    "$lastActive"
                };
                page.push(doc! {"$set":{"sortTime":{"$convert":{"input":path,"to":"long","onNull":0_i64,"onError":0_i64}}}});
                if !after.is_empty() {
                    let (t, id) = after
                        .split_once(':')
                        .ok_or(Error::Invalid("Invalid directory cursor."))?;
                    let t = t
                        .parse::<i64>()
                        .map_err(|_| Error::Invalid("Invalid directory cursor."))?;
                    page.push(doc! {"$match":{"$or":[{"sortTime":{cmp:t}},{"sortTime":t,"_id":{"$gt":id}}]}});
                }
                doc! {"$sort":{"sortTime":direction,"_id":1}}
            }
        };
        // Identity search needs the join before the page boundary. For ordinary
        // ID/creation pages, join only the selected 51 accounts after the sort.
        if searching {
            page.append(&mut pipeline.identities);
        }
        for word in search.split_whitespace() {
            let term = doc! {"$regex":regex_literal(word),"$options":"i"};
            let alternatives = [
                "_id",
                "profile.name",
                "profile.handle",
                "refs",
                "identities.service",
                "identities.name",
                "identities.verified",
                "identities.unverifiedEmail",
            ]
            .iter()
            .map(|field| doc! {(*field):term.clone()})
            .collect::<Vec<_>>();
            page.push(doc! {"$match":{"$or":alternatives}});
        }
        page.push(sort_stage);
        page.push(doc! {"$limit":(PAGE+1) as i64});
        page.append(&mut pipeline.identities);
        // Read counts and rows in one snapshot, but as separate cursors. This
        // keeps global counts independent of the search and avoids packing an
        // entire page of identities into one BSON document.
        let collection = self.db.collection::<Document>("users");
        let mut count_pipeline = pipeline.accounts.clone();
        count_pipeline.push(doc! {"$group":{"_id":"$role","n":{"$sum":1}}});
        let mut count_cursor = collection
            .aggregate(count_pipeline)
            .session(&mut tx)
            .await
            .map_err(storage_error("directory.counts"))?;
        let mut counts = [0; 3];
        while let Some(row) = count_cursor
            .next(&mut tx)
            .await
            .transpose()
            .map_err(storage_error("directory.counts"))?
        {
            if let Ok(role @ 0..=2) = row.get_i32("_id") {
                counts[role as usize] = super::app_updates::number(row.get("n"))
                    .unwrap_or(0)
                    .clamp(0, u32::MAX as i64) as u32;
            }
        }
        pipeline.accounts.extend(page);
        let mut cursor = collection
            .aggregate(pipeline.accounts)
            .session(&mut tx)
            .await
            .map_err(storage_error("directory.list"))?;
        let mut users = Vec::new();
        let mut boundary = String::new();
        let mut next = String::new();
        while let Some(row) = cursor
            .next(&mut tx)
            .await
            .transpose()
            .map_err(storage_error("directory.list"))?
        {
            if users.len() == PAGE {
                next = boundary;
                break;
            }
            let user = self.directory_user(&row, &admin);
            if users.len() + 1 == PAGE {
                boundary = if opts.sort == Sort::Id {
                    user.id.clone()
                } else {
                    format!(
                        "{}:{}",
                        row.get_i64("sortTime").map_err(|_| Error::Unavailable)?,
                        user.id
                    )
                };
            }
            users.push(user);
        }
        self.admin_id(token).await?;
        Ok(DirectoryPage {
            users,
            next,
            counts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{hash, test_replica::fixture};
    use super::*;
    use mongodb::bson::DateTime;

    #[tokio::test]
    #[ignore = "requires bundled mongod7; owns a temporary replica set"]
    async fn directory_filters_credentials_and_pages_across_equal_timestamps() {
        let (_dir, _process, repo) = fixture().await;
        let users = repo.db.collection::<Document>("users");
        let now = DateTime::now();
        let admin = hash("directory-admin");
        users
            .insert_one(
                doc! {"_id":"admin","type":"account","isAdmin":true,"loginCredentials":[],
                "services":{"resume":{"loginTokens":[{"hashedToken":"login","when":now}]}}},
            )
            .await
            .unwrap();
        repo.db
            .collection::<Document>("rustShellLinkedSessions")
            .insert_one(doc! {"_id":hash(&admin),
            "accountId":"admin","loginHash":"login","expires":now.timestamp_millis()+3600000})
            .await
            .unwrap();
        repo.db
            .collection::<Document>("settings")
            .insert_one(doc! {"_id":"organizationMembership",
            "value":{"emailToken":{"enabled":true,"domain":"*.example.org"}}})
            .await
            .unwrap();
        users.insert_many([
            doc! {"_id":"org","type":"account","primaryEmail":"work@team.example.org","loginCredentials":[{"id":"missing"},{"id":"mail"}],"nonloginCredentials":[{"id":"github"},{"id":"federated"}]},
            doc! {"_id":"mail","type":"credential","lastActive":now,"services":{"email":{"email":"work@team.example.org","tokens":[{"digest":"secret"}]}}},
            doc! {"_id":"federated","type":"credential","services":{"oidc":{"id":"federated-id","email":"federated@test"}}},
            doc! {"_id":"github","type":"credential","createdAt":now,"services":{"github":{"username":"octo","emails":[{"email":"verified@test","verified":true},{"email":"hidden@test","verified":false}]}},"unverifiedEmail":"claimed@test"},
        ]).await.unwrap();
        users.insert_many((0..52).map(|i|doc! {"_id":format!("visitor-{i:02}"),"type":"account","createdAt":now,"loginCredentials":[],"profile":{"name":"Equal timestamps"}})).await.unwrap();
        let active = DirectoryOptions {
            sort: Sort::LastActive,
            descending: true,
            roles: [false, true, false],
        };
        let page = repo
            .user_directory(&admin, "github work@team", "", active)
            .await
            .unwrap();
        assert_eq!(page.counts, [1, 1, 52]);
        assert_eq!(page.users.len(), 1);
        let row = &page.users[0];
        assert_eq!(row.effective_access, DirectAccess::Member);
        assert_eq!(row.last_active, date(Some(&Bson::DateTime(now))));
        assert_eq!(row.identities.len(), 4);
        assert!(row.identities[3].emails.is_empty());
        for verified in [true, false] {
            users
                .update_one(
                    doc! {"_id":"federated"},
                    doc! {"$set":{"services.oidc.email_verified":verified}},
                )
                .await
                .unwrap();
            let detail = repo.read_user(&admin, "org").await.unwrap();
            assert_eq!(
                detail.identities[3]
                    .emails
                    .iter()
                    .any(|e| e.email == "federated@test" && e.verified),
                verified
            );
        }
        assert_eq!(row.identities[0].id, "missing");
        assert!(row.identities[0].service.is_empty());
        let mail = &row.identities[1];
        assert!(
            mail.login && mail.organization && mail.emails[0].primary && mail.emails[0].verified
        );
        let github = &row.identities[2];
        assert!(!github.login && !github.organization);
        assert_eq!(github.name, "octo");
        assert_eq!(
            github
                .emails
                .iter()
                .map(|e| (&*e.email, e.verified))
                .collect::<Vec<_>>(),
            [("verified@test", true), ("claimed@test", false)]
        );
        let newest = repo
            .user_directory(
                &admin,
                "",
                "",
                DirectoryOptions {
                    sort: Sort::LastActive,
                    descending: true,
                    roles: [true; 3],
                },
            )
            .await
            .unwrap();
        assert_eq!(newest.users[0].id, "org");
        assert_eq!(newest.users[0].last_active, row.last_active);
        for descending in [false, true] {
            let options = || DirectoryOptions {
                sort: Sort::Created,
                descending,
                roles: [false, false, true],
            };
            let first = repo
                .user_directory(&admin, "timestamps", "", options())
                .await
                .unwrap();
            assert_eq!(first.users.len(), 50);
            let second = repo
                .user_directory(&admin, "timestamps", &first.next, options())
                .await
                .unwrap();
            assert_eq!(second.users.len(), 2);
            assert_eq!(second.users[0].id, "visitor-50");
            assert!(second.next.is_empty());
        }
        assert!(repo
            .user_directory(&admin, "secret", "", Default::default())
            .await
            .unwrap()
            .users
            .is_empty());
        assert!(repo
            .user_directory(&admin, "hidden@test", "", Default::default())
            .await
            .unwrap()
            .users
            .is_empty());
        assert!(repo.read_user(&admin, "org").await.unwrap().identities[1].organization);
    }
}
