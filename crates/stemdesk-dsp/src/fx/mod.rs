pub mod containers;
pub mod delay;
pub mod dynamic_eq;
pub mod dynamics;
pub mod filter;
pub mod image;
pub mod mod_fx;
pub mod room;
pub mod saturate;

use stemdesk_schema::{
    AudioProcessor, CanonicalFx, CanonicalFxKind, Param, ProcessContext, ProcessorTelemetry,
    RoomMode, StereoBlockMut, SvfMode,
};

use crate::DspError;
use crate::dsp_core::StereoIntDelay;
use crate::fx::containers::{MidSideFx, MultibandSplitFx, ParallelFx};
use crate::fx::delay::DelayFx;
use crate::fx::dynamic_eq::DynamicEqFx;
use crate::fx::dynamics::{DynamicsFx, LimiterFx, OttFx, TransientFx};
use crate::fx::filter::{DcBlockFx, EqFx, FilterFx, GainFx, SweepFx, WidthFx};
use crate::fx::image::ImageFx;
use crate::fx::mod_fx::{ChorusFx, DiffuserFx, PhaserFx};
use crate::fx::room::{ConvRoomFx, FdnRoomFx};
use crate::fx::saturate::{BitcrushFx, ClipperFx, MultibandDriveFx, SaturateFx};
use crate::inst::AssetBank;
use crate::param::ParamEvaluator;

pub struct WetMixWrapper {
    inner: Box<dyn AudioProcessor>,
    wet: Param,
    dry_delay: StereoIntDelay,
    dry_l: Vec<f64>,
    dry_r: Vec<f64>,
    ev_wet: ParamEvaluator,
}

impl WetMixWrapper {
    pub fn new(inner: Box<dyn AudioProcessor>, wet: Param) -> Self {
        let lat = inner.latency_samples();
        Self {
            inner,
            wet,
            dry_delay: StereoIntDelay::new(lat),
            dry_l: Vec::new(),
            dry_r: Vec::new(),
            ev_wet: ParamEvaluator::new(256),
        }
    }
}

impl AudioProcessor for WetMixWrapper {
    fn reset(&mut self, sr: u32, max_block_size: usize) {
        self.inner.reset(sr, max_block_size);
        let lat = self.inner.latency_samples();
        self.dry_delay = StereoIntDelay::new(lat);
        self.dry_l.resize(max_block_size, 0.0);
        self.dry_r.resize(max_block_size, 0.0);
        self.ev_wet = ParamEvaluator::new(max_block_size);
    }

    fn latency_samples(&self) -> usize {
        self.inner.latency_samples()
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let lat = self.inner.latency_samples();
        if self.dry_delay.len() != lat {
            self.dry_delay = StereoIntDelay::new(lat);
        }

        if let Param::Scalar(v) = self.wet
            && (v - 1.0).abs() < 1e-12
        {
            self.inner.process(io, ctx);
            return;
        }

        let n = ctx.block_len;
        if self.dry_l.len() < n {
            self.dry_l.resize(n, 0.0);
            self.dry_r.resize(n, 0.0);
        }

        for i in 0..n {
            let (dl, dr) = self.dry_delay.push_pop(io.left[i], io.right[i]);
            self.dry_l[i] = dl;
            self.dry_r[i] = dr;
        }

        self.inner.process(io, ctx);

        let wet_ctx = ProcessContext {
            sample_rate: ctx.sample_rate,
            musical_start_frame: ctx.musical_start_frame - (lat as i64),
            block_len: n,
            tempo_map: ctx.tempo_map,
            sidechain: None,
        };
        let wet_b = self.ev_wet.eval_block(&self.wet, &wet_ctx, (0.0, 1.0));
        for i in 0..n {
            let w = wet_b.at(i);
            let dl = self.dry_l[i];
            let dr = self.dry_r[i];
            io.left[i] = dl + (io.left[i] - dl) * w;
            io.right[i] = dr + (io.right[i] - dr) * w;
        }
    }

    fn reset_telemetry(&mut self) {
        self.inner.reset_telemetry();
    }

    fn telemetry(&self) -> ProcessorTelemetry {
        self.inner.telemetry()
    }

    fn take_error(&mut self) -> Option<String> {
        self.inner.take_error()
    }
}

pub fn build_processor(
    fx: &CanonicalFx,
    sample_rate: u32,
    max_block_size: usize,
    assets: &AssetBank,
) -> Result<Box<dyn AudioProcessor>, DspError> {
    let id = fx.id.clone();
    let fxt = fx.fx_type.clone();
    let sr = sample_rate;
    let mbs = max_block_size;

    let inner: Box<dyn AudioProcessor> = match &fx.kind {
        CanonicalFxKind::Hp { hz, q, slope_db } => Box::new(FilterFx::new(
            id,
            fxt,
            SvfMode::Hp,
            hz.clone(),
            q.clone(),
            Param::Scalar(0.0),
            *slope_db,
            sr,
            mbs,
        )),
        CanonicalFxKind::Lp { hz, q, slope_db } => Box::new(FilterFx::new(
            id,
            fxt,
            SvfMode::Lp,
            hz.clone(),
            q.clone(),
            Param::Scalar(0.0),
            *slope_db,
            sr,
            mbs,
        )),
        CanonicalFxKind::Bp { hz, q, slope_db } => Box::new(FilterFx::new(
            id,
            fxt,
            SvfMode::Bp,
            hz.clone(),
            q.clone(),
            Param::Scalar(0.0),
            *slope_db,
            sr,
            mbs,
        )),
        CanonicalFxKind::Notch { hz, q } => Box::new(FilterFx::new(
            id,
            fxt,
            SvfMode::Notch,
            hz.clone(),
            q.clone(),
            Param::Scalar(0.0),
            12,
            sr,
            mbs,
        )),
        CanonicalFxKind::Bell { hz, q, db } => Box::new(FilterFx::new(
            id,
            fxt,
            SvfMode::Bell,
            hz.clone(),
            q.clone(),
            db.clone(),
            12,
            sr,
            mbs,
        )),
        CanonicalFxKind::LowShelf { hz, q, db } => Box::new(FilterFx::new(
            id,
            fxt,
            SvfMode::LowShelf,
            hz.clone(),
            q.clone(),
            db.clone(),
            12,
            sr,
            mbs,
        )),
        CanonicalFxKind::HighShelf { hz, q, db } => Box::new(FilterFx::new(
            id,
            fxt,
            SvfMode::HighShelf,
            hz.clone(),
            q.clone(),
            db.clone(),
            12,
            sr,
            mbs,
        )),
        CanonicalFxKind::Allpass { hz, q } => Box::new(FilterFx::new(
            id,
            fxt,
            SvfMode::Allpass,
            hz.clone(),
            q.clone(),
            Param::Scalar(0.0),
            12,
            sr,
            mbs,
        )),
        CanonicalFxKind::Eq { bands, oversample } => {
            Box::new(EqFx::new(id, bands.clone(), *oversample, sr, mbs))
        }
        CanonicalFxKind::DynamicEq {
            bands,
            detector,
            lookahead_ms,
            oversample,
        } => Box::new(DynamicEqFx::new(
            id,
            bands.clone(),
            *detector,
            *lookahead_ms,
            *oversample,
            sr,
            mbs,
        )),
        CanonicalFxKind::Sweep { hz, q } => {
            Box::new(SweepFx::new(id, hz.clone(), q.clone(), sr, mbs))
        }
        CanonicalFxKind::Gain { db } => Box::new(GainFx::new(id, db.clone(), mbs)),
        CanonicalFxKind::Width { amount } => Box::new(WidthFx::new(id, amount.clone(), mbs)),
        CanonicalFxKind::Image {
            hz,
            low,
            high,
            phase,
        } => Box::new(ImageFx::new(
            id,
            *hz,
            low.clone(),
            high.clone(),
            *phase,
            sr,
            mbs,
        )),
        CanonicalFxKind::DcBlock { hz } => Box::new(DcBlockFx::new(id, *hz, sr)),
        CanonicalFxKind::Saturate {
            drive,
            trim,
            mode,
            oversample,
        } => Box::new(SaturateFx::new(
            id,
            drive.clone(),
            trim.clone(),
            *mode,
            *oversample,
            sr,
            mbs,
        )),
        CanonicalFxKind::Bitcrush { bits, rate_hz } => {
            Box::new(BitcrushFx::new(id, bits.clone(), rate_hz.clone(), sr, mbs))
        }
        CanonicalFxKind::Ott {
            low_hz,
            high_hz,
            depth,
            time,
            in_gain_db,
            out_gain_db,
            band_gains_db,
            upward_ratio,
            downward_ratio,
            max_up_db,
            bands,
        } => Box::new(OttFx::new(
            id,
            *low_hz,
            *high_hz,
            depth.clone(),
            *time,
            in_gain_db.clone(),
            out_gain_db.clone(),
            *band_gains_db,
            *upward_ratio,
            *downward_ratio,
            *max_up_db,
            bands.as_deref(),
            sr,
            mbs,
        )),
        CanonicalFxKind::Transient {
            attack_db,
            sustain_db,
            speed,
        } => Box::new(TransientFx::new(
            id,
            attack_db.clone(),
            sustain_db.clone(),
            *speed,
            sr,
            mbs,
        )),
        CanonicalFxKind::Clipper {
            ceiling_db,
            drive_db,
            knee_db,
            asymmetry,
            tone_hz,
            oversample,
        } => Box::new(ClipperFx::new(
            id,
            ceiling_db.clone(),
            drive_db.clone(),
            *knee_db,
            *asymmetry,
            *tone_hz,
            *oversample,
            sr,
            mbs,
        )),
        CanonicalFxKind::Chorus {
            rate_hz,
            depth_ms,
            delay_ms,
            feedback,
            hp_hz,
            lp_hz,
            width,
        } => Box::new(ChorusFx::new(
            id,
            rate_hz.clone(),
            depth_ms.clone(),
            *delay_ms,
            feedback.clone(),
            *hp_hz,
            *lp_hz,
            width.clone(),
            sr,
            mbs,
        )),
        CanonicalFxKind::Phaser {
            stages,
            rate_hz,
            min_hz,
            max_hz,
            feedback,
            stereo_phase,
        } => Box::new(PhaserFx::new(
            id,
            *stages,
            rate_hz.clone(),
            *min_hz,
            *max_hz,
            feedback.clone(),
            *stereo_phase,
            sr,
            mbs,
        )),
        CanonicalFxKind::Diffuser {
            stages,
            low_hz,
            freq_hz,
            spread,
            haas_ms,
        } => Box::new(DiffuserFx::new(
            id,
            *stages,
            *low_hz,
            freq_hz.clone(),
            spread.clone(),
            *haas_ms,
            sr,
            mbs,
        )),
        CanonicalFxKind::MultibandDrive {
            low_hz,
            high_hz,
            drive,
            gain,
            mode,
            oversample,
        } => Box::new(MultibandDriveFx::new(
            id,
            *low_hz,
            *high_hz,
            drive.clone(),
            gain.clone(),
            *mode,
            *oversample,
            sr,
            mbs,
        )),
        CanonicalFxKind::Compress {
            threshold,
            attack,
            release,
            ratio,
            depth,
            makeup_db,
            knee,
            detector,
            sc_hp_hz,
            lookahead_ms,
        } => Box::new(DynamicsFx::new(
            id,
            false,
            threshold.clone(),
            attack.clone(),
            release.clone(),
            ratio.clone(),
            depth.clone(),
            makeup_db.clone(),
            *knee,
            *detector,
            *sc_hp_hz,
            *lookahead_ms,
            sr,
            mbs,
        )),
        CanonicalFxKind::Duck {
            threshold,
            attack,
            release,
            ratio,
            depth,
            makeup_db,
            knee,
            detector,
            sc_hp_hz,
            lookahead_ms,
        } => Box::new(DynamicsFx::new(
            id,
            true,
            threshold.clone(),
            attack.clone(),
            release.clone(),
            ratio.clone(),
            depth.clone(),
            makeup_db.clone(),
            *knee,
            *detector,
            *sc_hp_hz,
            *lookahead_ms,
            sr,
            mbs,
        )),
        CanonicalFxKind::Limit {
            ceiling_dbtp,
            drive_db,
            lookahead_ms,
            release_ms,
            true_peak,
            link,
        } => Box::new(LimiterFx::new(
            id,
            ceiling_dbtp.clone(),
            drive_db.clone(),
            *lookahead_ms,
            *release_ms,
            *true_peak,
            *link,
            sr,
            mbs,
        )),
        CanonicalFxKind::Delay {
            beats,
            ms,
            feedback,
            pingpong,
            damping_hz,
            hp_hz,
            mod_rate_hz,
            mod_depth_ms,
            max_delay_ms,
        } => Box::new(DelayFx::new(
            id,
            beats.clone(),
            ms.clone(),
            feedback.clone(),
            *pingpong,
            damping_hz.clone(),
            hp_hz.clone(),
            mod_rate_hz.clone(),
            mod_depth_ms.clone(),
            *max_delay_ms,
            sr,
            mbs,
        )),
        CanonicalFxKind::Room {
            mode,
            seconds,
            pre_delay_ms,
            ir_file,
            hp_hz,
            lp_hz,
            damping_hz,
            width,
            seed,
        } => match mode {
            RoomMode::Fdn => Box::new(FdnRoomFx::new(
                id,
                *seconds,
                *pre_delay_ms,
                *hp_hz,
                *lp_hz,
                damping_hz.clone(),
                width.clone(),
                sr,
                mbs,
            )),
            RoomMode::Conv => {
                let ir_asset = if let Some(p) = ir_file {
                    Some(assets.buffers.get(p).cloned().ok_or_else(|| {
                        DspError::Message(format!(
                            "IR asset not preloaded in AssetBank: {}",
                            p.display()
                        ))
                    })?)
                } else {
                    None
                };
                Box::new(ConvRoomFx::new(
                    id,
                    *seconds,
                    *pre_delay_ms,
                    *hp_hz,
                    *lp_hz,
                    width.clone(),
                    *seed,
                    ir_asset,
                    sr,
                    mbs,
                ))
            }
        },
        CanonicalFxKind::Parallel { dry_db, branches } => Box::new(ParallelFx::new(
            id,
            dry_db.clone(),
            branches,
            sr,
            mbs,
            assets,
        )?),
        CanonicalFxKind::MultibandSplit {
            low_hz,
            high_hz,
            low,
            mid,
            high,
            wet,
        } => Box::new(MultibandSplitFx::new(
            id,
            *low_hz,
            *high_hz,
            low,
            mid,
            high,
            wet.clone(),
            sr,
            mbs,
            assets,
        )?),
        CanonicalFxKind::MidSide { mid, side } => {
            Box::new(MidSideFx::new(id, mid, side, sr, mbs, assets)?)
        }
        CanonicalFxKind::Clap { plugin, .. } => {
            return Err(DspError::Message(format!(
                "CLAP FX `{plugin}` must be built by stemdesk-clap/stemdesk-engine"
            )));
        }
    };

    if matches!(fx.wet, Param::Scalar(v) if (v - 1.0).abs() < 1e-12) {
        Ok(inner)
    } else {
        Ok(Box::new(WetMixWrapper::new(inner, fx.wet.clone())))
    }
}
