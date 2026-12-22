//! The Live track a plugin instance sits on (IInfoListener channel context).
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
