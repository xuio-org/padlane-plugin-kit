//! Who an instance is: the Live track a plugin instance sits on (IInfoListener channel context) and process-wide
//! instance ids (a duplicated device restores its source's uuid while the source is live: it gets a new one).
use serde_json::{json, Value};
use std::sync::Mutex;
use vst3::Steinberg::Vst::ChannelContext::*;
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::ComRef;

/// The track: name (None = not reported or empty), index, colour 0xRRGGBB.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub name: Option<String>,
    pub index: Option<i64>,
    pub colour: Option<u32>,
}

impl Track {
    pub fn json(&self) -> Value {
        json!({"name": self.name, "index": self.index, "colour": self.colour})
    }

    /// Applies one setChannelContextInfos call. Calls are partial: unreported keys keep their last value; a
    /// reported empty name is None. Returns false for a null list.
    ///
    /// # Safety
    /// `list` is null or an attribute list of the host.
    pub(crate) unsafe fn read(&mut self, list: *mut IAttributeList) -> bool {
        let Some(l) = ComRef::from_raw(list) else { return false };
        let mut buf = [0u16; 256];
        if l.getString(kChannelNameKey, buf.as_mut_ptr(), (buf.len() * 2) as u32) == kResultOk {
            self.name = Some(crate::text::wstr(&buf)).filter(|s| !s.is_empty());
        }
        let mut v: int64 = 0;
        if l.getInt(kChannelIndexKey, &mut v) == kResultOk {
            self.index = Some(v);
        }
        if l.getInt(kChannelColorKey, &mut v) == kResultOk {
            self.colour = Some(v as u32 & 0x00FF_FFFF);
        }
        true
    }
}

static LIVE_IDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The id an instance gets: `want` unless another live instance of this process holds it (then a new uuid v4).
/// `old` (this instance's previous id) is released first.
pub fn claim_instance_id(old: Option<&str>, want: Option<&str>) -> String {
    let mut ids = LIVE_IDS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(o) = old {
        ids.retain(|x| x != o);
    }
    let id = match want {
        Some(w) if !w.is_empty() && !ids.iter().any(|x| x == w) => w.to_string(),
        _ => uuid::Uuid::new_v4().to_string(),
    };
    ids.push(id.clone());
    id
}

pub fn release_instance_id(id: &str) {
    LIVE_IDS.lock().unwrap_or_else(|e| e.into_inner()).retain(|x| x != id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_while_live() {
        let a = claim_instance_id(None, Some("test-a"));
        assert_eq!(a, "test-a");
        let b = claim_instance_id(None, Some("test-a"));
        assert_ne!(b, a, "a duplicated device gets a new id");
        release_instance_id(&a);
        let c = claim_instance_id(Some(&b), Some("test-a"));
        assert_eq!(c, "test-a", "free again after the source went away");
        release_instance_id(&c);
        assert_eq!(Track::default().json(), json!({"name": null, "index": null, "colour": null}));
    }
}
