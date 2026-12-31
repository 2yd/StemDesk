pub mod clips;
pub mod drum_rack;
pub mod modular;
pub mod modular_nodes;
pub mod sampler;
pub mod stack;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use stemdesk_schema::{AudioSource, CanonicalSource, StereoBuffer};

use crate::DspError;
use crate::inst::clips::AudioClipSource;
use crate::inst::drum_rack::DrumRackSource;
use crate::inst::modular::ModularSource;
use crate::inst::sampler::SamplerSource;
use crate::inst::stack::StackSource;
use crate::io::read_audio;

#[derive(Debug, Default, Clone)]
pub struct AssetBank {
    pub buffers: HashMap<PathBuf, Arc<StereoBuffer>>,
}

impl AssetBank {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_or_get(
        &mut self,
        path: &Path,
        target_sr: u32,
    ) -> Result<Arc<StereoBuffer>, DspError> {
        if let Some(existing) = self.buffers.get(path)
            && existing.sample_rate == target_sr
        {
            return Ok(Arc::clone(existing));
        }
        let buf = Arc::new(read_audio(path, target_sr)?);
        self.buffers.insert(path.to_path_buf(), Arc::clone(&buf));
        Ok(buf)
    }

    pub fn get(&self, path: &Path) -> Result<Arc<StereoBuffer>, DspError> {
        self.buffers.get(path).cloned().ok_or_else(|| {
            DspError::Message(format!(
                "Audio asset not preloaded in AssetBank: {}",
                path.display()
            ))
        })
    }
}

pub fn build_source(
    src: &CanonicalSource,
    sample_rate: u32,
    max_block_size: usize,
    assets: &AssetBank,
) -> Result<Box<dyn AudioSource>, DspError> {
    match src {
        CanonicalSource::AudioClips { clips } => {
            let mut bufs = Vec::with_capacity(clips.len());
            for c in clips {
                bufs.push(assets.get(&c.file)?);
            }
            Ok(Box::new(AudioClipSource::new(clips, bufs, sample_rate)))
        }
        CanonicalSource::Stack { spec, .. } => Ok(Box::new(StackSource::new(
            spec.as_ref().clone(),
            sample_rate,
            max_block_size,
        ))),
        CanonicalSource::Sampler { spec, .. } => {
            let mut bufs = Vec::with_capacity(spec.zones.len());
            for z in &spec.zones {
                bufs.push(assets.get(&z.file)?);
            }
            Ok(Box::new(SamplerSource::new(spec, bufs, sample_rate)))
        }
        CanonicalSource::Modular { spec, .. } => Ok(Box::new(ModularSource::new(
            spec.clone(),
            sample_rate,
            max_block_size,
        )?)),
        CanonicalSource::DrumRack { spec, .. } => Ok(Box::new(DrumRackSource::new(
            spec,
            sample_rate,
            max_block_size,
        )?)),
        CanonicalSource::Clap { spec, .. } => Err(DspError::Message(format!(
            "CLAP instrument `{}` must be built by stemdesk-clap/stemdesk-engine",
            spec.plugin
        ))),
    }
}
