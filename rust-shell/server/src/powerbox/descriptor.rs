//! Match application-defined tag schemas using Cap'n Proto's checked wire readers.
use crate::sandstorm_capnp::powerbox_capnp::powerbox_descriptor;
use capnp::{
    any_pointer_list,
    private::layout::{ElementSize, ListReader, PointerReader, PointerType, StructReader},
    traits::FromPointerReader,
};

pub(crate) fn decode_descriptor(
    packed: &str,
) -> capnp::Result<capnp::message::Reader<capnp::serialize::OwnedSegments>> {
    use base64::{
        engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD},
        Engine,
    };
    let text = packed.trim_end_matches('=');
    let bytes = URL_SAFE_NO_PAD
        .decode(text)
        .or_else(|_| STANDARD_NO_PAD.decode(text))
        .map_err(|_| capnp::Error::failed("Invalid Powerbox descriptor".into()))?;
    capnp::serialize_packed::read_message(bytes.as_slice(), crate::transport::options())
}
struct Pointer<'a>(PointerReader<'a>);
impl<'a> FromPointerReader<'a> for Pointer<'a> {
    fn get_from_pointer(
        p: &PointerReader<'a>,
        _: Option<&'a [capnp::Word]>,
    ) -> capnp::Result<Self> {
        Ok(Self(*p))
    }
}

fn matches(query: PointerReader<'_>, candidate: PointerReader<'_>) -> capnp::Result<bool> {
    use PointerType::*;
    Ok(
        match (query.get_pointer_type()?, candidate.get_pointer_type()?) {
            (Null, _) | (_, Null) => true,
            (Struct, Struct) => {
                struct_matches(query.get_struct(None)?, candidate.get_struct(None)?)?
            }
            (List, List) => list_matches(any_list(query)?, any_list(candidate)?)?,
            _ => false,
        },
    )
}
fn struct_matches(query: StructReader<'_>, candidate: StructReader<'_>) -> capnp::Result<bool> {
    let (a, b) = (
        query.get_data_section_as_blob(),
        candidate.get_data_section_as_blob(),
    );
    let common = a.len().min(b.len());
    if a[..common] != b[..common]
        || a[common..]
            .iter()
            .chain(&b[common..])
            .any(|byte| *byte != 0)
    {
        return Ok(false);
    }
    for i in 0..query
        .get_pointer_section_size()
        .min(candidate.get_pointer_section_size())
    {
        if !matches(
            query.get_pointer_field(i as usize),
            candidate.get_pointer_field(i as usize),
        )? {
            return Ok(false);
        }
    }
    Ok(true)
}
fn any_list(p: PointerReader<'_>) -> capnp::Result<ListReader<'_>> {
    // Void reads preserve the wire element size, except for bit lists which
    // Cap'n Proto requires callers to read explicitly.
    match p.get_list(ElementSize::Void, None) {
        Err(e) if e.kind == capnp::ErrorKind::FoundBitListWhereStructListWasExpected => {
            p.get_list(ElementSize::Bit, None)
        }
        other => other,
    }
}
fn list_matches(query: ListReader<'_>, candidate: ListReader<'_>) -> capnp::Result<bool> {
    use ElementSize::*;
    let query_raw = any_pointer_list::Reader { reader: query };
    let candidate_raw = any_pointer_list::Reader { reader: candidate };
    let size = capnp::raw::get_list_element_size(query_raw);
    if size != capnp::raw::get_list_element_size(candidate_raw) {
        return Ok(false);
    }
    if size == InlineComposite {
        for i in 0..query.len() {
            let mut found = false;
            for j in 0..candidate.len() {
                if struct_matches(query.get_struct_element(i), candidate.get_struct_element(j))? {
                    found = true;
                    break;
                }
            }
            if !found {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if query.len() != candidate.len() {
        return Ok(false);
    }
    if size == Pointer {
        for i in 0..query.len() {
            if !matches(
                query.get_pointer_element(i),
                candidate.get_pointer_element(i),
            )? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let (a, b) = (
        capnp::raw::get_list_bytes(query_raw),
        capnp::raw::get_list_bytes(candidate_raw),
    );
    if size == Bit && !query.len().is_multiple_of(8) {
        let last = a.len() - 1;
        let mask = (1 << (query.len() % 8)) - 1;
        return Ok(a[..last] == b[..last] && (a[last] ^ b[last]) & mask == 0);
    }
    Ok(a == b)
}

#[derive(Clone)]
pub(crate) struct Tag {
    pub id: String,
    pub value: Option<Vec<u8>>,
}
#[cfg(test)]
pub(crate) fn query_tags(packed: &str) -> capnp::Result<Vec<Tag>> {
    Ok(query_clause(packed)?.tags)
}

pub(crate) struct Clause {
    pub tags: Vec<Tag>,
    pub quality: powerbox_descriptor::MatchQuality,
}
impl Clause {
    pub fn only(&self, id: u64) -> bool {
        !self.tags.is_empty() && self.tags.iter().all(|tag| tag.id.parse() == Ok(id))
    }
}

pub(crate) fn query_clause(packed: &str) -> capnp::Result<Clause> {
    let message = decode_descriptor(packed)?;
    let descriptor = message.get_root::<powerbox_descriptor::Reader>()?;
    let tags = descriptor
        .get_tags()?
        .iter()
        .map(|tag| {
            let value = tag.get_value();
            let bytes = if value.is_null() {
                None
            } else {
                let mut m = capnp::message::Builder::new_default();
                m.set_root(value)?;
                Some(capnp::serialize::write_message_to_words(&m))
            };
            Ok(Tag {
                id: tag.get_id().to_string(),
                value: bytes,
            })
        })
        .collect::<capnp::Result<_>>()?;
    Ok(Clause {
        tags,
        quality: descriptor.get_quality()?,
    })
}
pub(crate) fn value_matches(query: &[u8], candidate: &[u8]) -> capnp::Result<bool> {
    let a = capnp::serialize::read_message(query, crate::transport::options())?;
    let b = capnp::serialize::read_message(candidate, crate::transport::options())?;
    matches(a.get_root::<Pointer>()?.0, b.get_root::<Pointer>()?.0)
}
#[cfg(test)]
mod tests {
    use super::*;
    use capnp::{message::Builder, serialize::write_message_to_words};
    #[test]
    fn struct_lists_match_subsets_and_bit_lists_match_exactly() {
        let list = |ids: &[u64]| {
            let mut msg = Builder::new_default();
            let mut values = msg
                .initn_root::<capnp::struct_list::Builder<powerbox_descriptor::tag::Owned>>(
                    ids.len() as u32,
                );
            for (i, id) in ids.iter().enumerate() {
                values.reborrow().get(i as u32).set_id(*id);
            }
            write_message_to_words(&msg)
        };
        assert!(value_matches(&list(&[2, 1]), &list(&[1, 2, 3])).unwrap());
        assert!(!value_matches(&list(&[1, 2, 3]), &list(&[2, 1])).unwrap());
        let bits = |bits: &[bool]| {
            let mut msg = Builder::new_default();
            let mut values =
                msg.initn_root::<capnp::primitive_list::Builder<bool>>(bits.len() as u32);
            for (i, bit) in bits.iter().enumerate() {
                values.set(i as u32, *bit);
            }
            write_message_to_words(&msg)
        };
        assert!(value_matches(&bits(&[true, false]), &bits(&[true, false])).unwrap());
        assert!(!value_matches(&bits(&[true, false]), &bits(&[true, true])).unwrap());
        assert!(!value_matches(&bits(&[]), &list(&[])).unwrap());
    }
}
