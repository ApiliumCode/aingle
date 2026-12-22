// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use adk::prelude::*;
use derive_more::*;

#[derive(Debug, Serialize, Deserialize, SerializedBytes)]
struct CreateMessageInput {
    channel_hash: EntryHash,
    content: String,
}

#[adk_entry(id = "channel")]
#[derive(Constructor)]
pub struct Channel {
    name: String,
}

#[adk_entry(id = "channel_message")]
#[derive(Constructor)]
pub struct ChannelMessage {
    message: String,
}

entry_defs![
    Path::entry_def(),
    Channel::entry_def(),
    ChannelMessage::entry_def()
];

fn channels_path() -> Path {
    let path = Path::from("channels");
    path.ensure().expect("Couldn't ensure path");
    path
}

#[adk_extern]
fn create_channel(name: String) -> ExternResult<EntryHash> {
    debug!("channel name {:?}", name);
    let path = channels_path();
    let channel = Channel::new(name);
    let channel_hash = hash_entry(&channel)?;
    let sb: SerializedBytes = channel_hash.clone().try_into().unwrap();
    create_entry(&channel)?;
    debug!("sb in channel {:?}", sb);
    create_link(hash_entry(&path)?, channel_hash.clone(), ())?;
    Ok(channel_hash)
}

#[adk_extern]
fn create_message(input: crate::CreateMessageInput) -> ExternResult<EntryHash> {
    debug!("{:?}", input);
    let CreateMessageInput {
        channel_hash,
        content,
    } = input;
    let message = ChannelMessage::new(content);
    let message_hash = hash_entry(&message)?;
    create_entry(&message)?;
    create_link(channel_hash, message_hash.clone(), ())?;
    Ok(message_hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aingle_middleware_bytes::{decode, encode};

    #[test]
    fn messagepack_accepts_legacy_and_current_unit_variants() {
        // Old guests used a one-entry map with a nil value for unit variants.
        for bytes in [&b"\x81\xa6Latest\xc0"[..], &b"\xa6Latest"[..]] {
            assert_eq!(
                decode::<_, GetStrategy>(bytes).unwrap(),
                GetStrategy::Latest
            );
        }
    }

    #[test]
    fn legacy_guests_can_read_unit_variants_at_any_depth() {
        let latest = GetStrategy::Latest;
        assert_eq!(encode(&latest).unwrap(), b"\x81\xa6Latest\xc0");
        let nested = vec![Some((latest, 1_u8))];
        let wire = b"\x91\x92\x81\xa6Latest\xc0\x01";
        assert_eq!(encode(&nested).unwrap(), wire);
        assert_eq!(
            decode::<_, Vec<Option<(GetStrategy, u8)>>>(wire).unwrap(),
            nested
        );
    }

    #[test]
    fn messagepack_preserves_header_tuples_and_named_entry_fields() {
        let timestamp = Timestamp(1_588_706_164, 266_431_045);
        let fixture = b"\x92\xce\x5e\xb1\xbb\x74\xce\x0f\xe1\x6a\x45";
        assert_eq!(encode(&timestamp).unwrap(), fixture);
        assert_eq!(decode::<_, Timestamp>(fixture).unwrap(), timestamp);
        assert_eq!(
            encode(&Channel::new("x".into())).unwrap(),
            b"\x81\xa4name\xa1x"
        );
    }
}
