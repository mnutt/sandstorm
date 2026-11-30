//! Metadata and persistence for a grain-held UiView. Opening a UI session
//! requires a human principal and is deliberately left to the gateway.
use super::{error, Picture, Services};
use crate::repository::Repository;
use crate::sandstorm_capnp::{
    grain_capnp::ui_view,
    persistent_capnp::persistent,
    persistentuiview_capnp::persistent_ui_view,
    supervisor_capnp::{api_token_owner, system_persistent},
};
use capnp::{
    dynamic_value::{Builder, Reader},
    introspect::TypeVariant as Type,
};
use mongodb::bson::{Bson, Document};
use std::{rc::Rc, sync::Arc};

struct View {
    repo: Arc<Repository>,
    services: Option<Rc<Services>>,
    template: Document,
}
pub(crate) fn client(
    repo: Arc<Repository>,
    services: Option<Rc<Services>>,
    template: Document,
) -> capnp::capability::Client {
    let view: persistent_ui_view::Client = capnp_rpc::new_client(View {
        repo,
        services,
        template,
    });
    view.client
}
impl persistent_ui_view::Server for View {}
impl system_persistent::Server for View {}
impl ui_view::Server for View {
    async fn get_view_info(
        self: Rc<Self>,
        _: ui_view::GetViewInfoParams,
        mut results: ui_view::GetViewInfoResults,
    ) -> capnp::Result<()> {
        if let Some(session) = &self.services {
            session.authorize().await?;
        }
        let (info, icon) = self
            .repo
            .claimed_view_info(&self.template)
            .await
            .map_err(error)?;
        let mut out = results.get();
        let Builder::Struct(fields) = out.reborrow().into() else {
            unreachable!()
        };
        fill(fields, &info)?;
        out.set_grain_icon(capnp_rpc::new_client(Picture(icon)));
        Ok(())
    }
}
impl persistent::Server<capnp::data::Owned, api_token_owner::Owned> for View {
    async fn save(
        self: Rc<Self>,
        params: capnp::capability::Params<
            persistent::save_params::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
        mut results: capnp::capability::Results<
            persistent::save_results::Owned<capnp::data::Owned, api_token_owner::Owned>,
        >,
    ) -> capnp::Result<()> {
        if let Some(session) = &self.services {
            session.authorize().await?;
        }
        let params = params.get()?;
        if !params.has_seal_for() {
            return Err(error("A saved capability requires an owner"));
        }
        let secret = self
            .repo
            .save_claimed_view(&self.template, params.get_seal_for()?)
            .await
            .map_err(error)?;
        results.get().set_sturdy_ref(secret.as_bytes())
    }
}

// Restore cached ViewInfo in the canonical Mongo representation. Resolve fields by
// schema so old documents can omit fields and newer documents can add them.
fn fill(mut out: capnp::dynamic_struct::Builder<'_>, doc: &Document) -> capnp::Result<()> {
    let invalid = || error("Invalid stored view metadata");
    for (name, value) in doc {
        let Some(field) = out.get_schema().find_field_by_name(name)? else {
            continue;
        };
        let scalar = match (field.get_type().which(), value) {
            (Type::Struct(_), Bson::Document(row)) => {
                let Builder::Struct(child) = out.reborrow().init(field)? else {
                    unreachable!()
                };
                fill(child, row)?;
                continue;
            }
            (Type::List(_), Bson::Array(rows)) => {
                let Builder::List(mut list) = out
                    .reborrow()
                    .initn(field, rows.len().try_into().map_err(|_| invalid())?)?
                else {
                    unreachable!()
                };
                for (i, row) in rows.iter().enumerate() {
                    let index = i as u32;
                    match (list.reborrow().get(index)?, row) {
                        (Builder::Struct(item), Bson::Document(row)) => fill(item, row)?,
                        (Builder::Bool(_), Bson::Boolean(bit)) => {
                            list.set(index, Reader::Bool(*bit))?
                        }
                        _ => return Err(invalid()),
                    }
                }
                continue;
            }
            (Type::AnyPointer, Bson::Binary(data)) => {
                let msg = capnp::serialize::read_message(
                    data.bytes.as_slice(),
                    crate::transport::options(),
                )?;
                let Builder::AnyPointer(mut ptr) = out.reborrow().init(field)? else {
                    unreachable!()
                };
                ptr.set_as::<capnp::any_pointer::Owned>(
                    msg.get_root::<capnp::any_pointer::Reader>()?,
                )?;
                continue;
            }
            (Type::AnyPointer, Bson::Null) => continue,
            (Type::Void, Bson::Null) => Reader::Void,
            (Type::Bool, Bson::Boolean(v)) => Reader::Bool(*v),
            (Type::Text, Bson::String(s)) => Reader::Text(s.as_str().into()),
            (Type::UInt64, Bson::String(s)) => Reader::UInt64(s.parse().map_err(|_| invalid())?),
            (Type::UInt16, Bson::Int32(n)) => {
                Reader::UInt16((*n).try_into().map_err(|_| invalid())?)
            }
            (Type::Enum(raw), Bson::String(name)) => {
                let schema = capnp::schema::EnumSchema::new(raw);
                let mut ordinal = None;
                for enumerant in schema.get_enumerants()? {
                    if enumerant.get_proto().get_name()?.to_str()? == name {
                        ordinal = Some(enumerant.get_ordinal());
                        break;
                    }
                }
                Reader::Enum(capnp::dynamic_value::Enum::new(
                    ordinal.ok_or_else(invalid)?,
                    schema,
                ))
            }
            _ => return Err(invalid()),
        };
        out.set(field, scalar)?;
    }
    Ok(())
}
