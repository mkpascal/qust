// A plugin's binary, loaded: its factory and the effect class Qust uses from it. Loading is the
// platform's (`LoadLibraryExW` on Windows, `CFBundle` on macOS); the rest is VST3's.
//
// Binaries stay loaded until Qust exits once loaded (as most hosts do): unloading code whose
// threads or callbacks may still be around is how hosts crash, and a binary costs little next
// to its instances, which do go with the engine.

use super::objects::{text, HostApp};
use super::platform;
use crate::bundle::Located;
use std::ffi::c_void;
use vst3::Steinberg::Vst::IHostApplication;
use vst3::Steinberg::*;
use vst3::{ComPtr, ComWrapper, Interface};

pub const NO_EFFECT: &str = "This plugin has no audio effect in it.";
pub const INSTRUMENT: &str = "This is an instrument, not an effect: it makes sound instead of processing it.";
pub const NOT_STARTED: &str = "The plugin couldn't start.";

// "Audio Module Class": kVstAudioEffectClass, the processors (effects and instruments alike).
const AUDIO_CLASS: &str = "Audio Module Class";

#[derive(Clone)]
pub struct ClassInfo {
    pub cid: TUID,
    pub name: String,
    pub vendor: String,
}

pub struct Module {
    _library: platform::Library,
    pub factory: ComPtr<IPluginFactory>,
    pub class: ClassInfo,
}

impl Module {
    pub fn load(located: &Located, host: &ComWrapper<HostApp>) -> Result<Module, String> {
        let (library, factory) = platform::Library::load(located)?;
        unsafe {
            let factory = ComPtr::from_raw(factory).ok_or(NOT_STARTED)?;
            if let Some(factory3) = factory.cast::<IPluginFactory3>() {
                if let Some(context) = host.as_com_ref::<IHostApplication>() {
                    factory3.setHostContext(context.as_ptr() as *mut FUnknown);
                }
            }
            let class = effect_class(&factory)?;
            Ok(Module { _library: library, factory, class })
        }
    }

    /// Makes one of the class's objects, as `I`.
    pub unsafe fn create<I: Interface>(&self, cid: &TUID) -> Option<ComPtr<I>> {
        let mut object: *mut c_void = std::ptr::null_mut();
        let iid = I::IID;
        let result = self.factory.createInstance(cid.as_ptr(), iid.as_ptr() as *const _, &mut object);
        if result != kResultOk {
            return None;
        }
        ComPtr::from_raw(object as *mut I)
    }
}

// The effect among the factory's classes: an audio processor that is an effect ("Fx" in its
// subcategories), else the first audio processor that isn't only an instrument.
unsafe fn effect_class(factory: &ComPtr<IPluginFactory>) -> Result<ClassInfo, String> {
    let mut vendor = String::new();
    let mut info: PFactoryInfo = std::mem::zeroed();
    if factory.getFactoryInfo(&mut info) == kResultOk {
        vendor = text(&info.vendor);
    }
    let factory2 = factory.cast::<IPluginFactory2>();
    let mut candidates: Vec<(ClassInfo, String)> = Vec::new();
    for index in 0..factory.countClasses().max(0) {
        let found = match &factory2 {
            Some(factory2) => {
                let mut info: PClassInfo2 = std::mem::zeroed();
                (factory2.getClassInfo2(index, &mut info) == kResultOk).then(|| (info.cid, text(&info.category), text(&info.name), text(&info.vendor), text(&info.subCategories)))
            }
            None => {
                let mut info: PClassInfo = std::mem::zeroed();
                (factory.getClassInfo(index, &mut info) == kResultOk).then(|| (info.cid, text(&info.category), text(&info.name), String::new(), String::new()))
            }
        };
        let Some((cid, category, name, class_vendor, subcategories)) = found else { continue };
        if category == AUDIO_CLASS {
            let vendor = if class_vendor.is_empty() { vendor.clone() } else { class_vendor };
            candidates.push((ClassInfo { cid, name, vendor }, subcategories));
        }
    }
    let has = |subcategories: &str, wanted: &str| subcategories.split('|').any(|part| part.trim().eq_ignore_ascii_case(wanted));
    if let Some((class, _)) = candidates.iter().find(|(_, subcategories)| has(subcategories, "Fx")) {
        return Ok(class.clone());
    }
    if let Some((class, _)) = candidates.iter().find(|(_, subcategories)| !has(subcategories, "Instrument")) {
        return Ok(class.clone());
    }
    Err(if candidates.is_empty() { NO_EFFECT.into() } else { INSTRUMENT.into() })
}
