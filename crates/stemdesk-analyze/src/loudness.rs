use std::f64::consts::PI;

#[derive(Debug, Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    const fn new(b0: f64, b1: f64, b2: f64, a1: f64, a2: f64) -> Self {
        Self {
            b0,
            b1,
            b2,
            a1,
            a2,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

#[derive(Debug, Clone, Copy)]
struct KWeightFilter {
    stage1: Biquad,
    stage2: Biquad,
}

impl KWeightFilter {
    fn new(sample_rate: u32) -> Self {
        if sample_rate == 48_000 {
            Self {
                stage1: Biquad::new(
                    1.535_124_859_586_97,
                    -2.691_696_189_406_38,
                    1.198_392_810_852_85,
                    -1.690_659_293_182_41,
                    0.732_480_774_215_85,
                ),
                stage2: Biquad::new(1.0, -2.0, 1.0, -1.990_047_454_833_98, 0.990_072_250_366_21),
            }
        } else {
            let sr = sample_rate as f64;
            let f0 = 1_681.974_450_955_533;
            let g_db = 3.999_843_853_973_347;
            let q = 0.707_175_236_955_419_6;
            let k = (PI * f0 / sr).tan();
            let vh = 10.0_f64.powf(g_db / 20.0);
            let vb = vh.powf(0.499_666_774_154_541_6);
            let a0 = 1.0 + k / q + k * k;
            let stage1 = Biquad::new(
                (vh + vb * k / q + k * k) / a0,
                2.0 * (k * k - vh) / a0,
                (vh - vb * k / q + k * k) / a0,
                2.0 * (k * k - 1.0) / a0,
                (1.0 - k / q + k * k) / a0,
            );

            let f0_hp = 38.135_470_876_024_44;
            let q_hp = 0.500_327_037_323_877_3;
            let k_hp = (PI * f0_hp / sr).tan();
            let a0_hp = 1.0 + k_hp / q_hp + k_hp * k_hp;
            let stage2 = Biquad::new(
                1.0,
                -2.0,
                1.0,
                2.0 * (k_hp * k_hp - 1.0) / a0_hp,
                (1.0 - k_hp / q_hp + k_hp * k_hp) / a0_hp,
            );

            Self { stage1, stage2 }
        }
    }

    #[inline]
    fn process(&mut self, x: f64) -> f64 {
        let y1 = self.stage1.process(x);
        self.stage2.process(y1)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LoudnessMetrics {
    pub lufs_i: Option<f64>,
    pub lufs_s_max: Option<f64>,
    pub lufs_s_min: Option<f64>,
    pub lufs_m_max: Option<f64>,
    pub lra_lu: Option<f64>,
}

#[inline]
fn energy_to_lufs(energy: f64) -> f64 {
    -0.691 + 10.0 * energy.log10()
}

pub fn measure_loudness(left: &[f64], right: &[f64], sample_rate: u32) -> LoudnessMetrics {
    let n = left.len().min(right.len());
    if n == 0 || sample_rate == 0 {
        return LoudnessMetrics::default();
    }

    let hop = ((sample_rate as usize) / 10).max(1);
    let padded_len = n.max(hop * 4);
    let num_hops = padded_len / hop;

    let mut fl = KWeightFilter::new(sample_rate);
    let mut fr = KWeightFilter::new(sample_rate);

    let mut hop_power = Vec::with_capacity(num_hops);
    let inv_hop = 1.0 / (hop as f64);
    for h in 0..num_hops {
        let start = h * hop;
        let end = start + hop;
        let mut sum_sq = 0.0;
        for i in start..end {
            let xl = if i < n { left[i] } else { 0.0 };
            let xr = if i < n { right[i] } else { 0.0 };
            let yl = fl.process(xl);
            let yr = fr.process(xr);
            sum_sq += yl * yl + yr * yr;
        }
        hop_power.push(sum_sq * inv_hop);
    }

    let abs_gate = 10.0_f64.powf((-70.0 + 0.691) / 10.0);

    let mut m_energies = Vec::with_capacity(hop_power.len().saturating_sub(3));
    for w in hop_power.windows(4) {
        m_energies.push(0.25 * (w[0] + w[1] + w[2] + w[3]));
    }

    let mut abs_sum = 0.0;
    let mut abs_cnt = 0usize;
    let mut m_max = f64::NEG_INFINITY;
    for &e in &m_energies {
        if e > abs_gate {
            abs_sum += e;
            abs_cnt += 1;
            if e > m_max {
                m_max = e;
            }
        }
    }

    let lufs_m_max = if m_max.is_finite() && m_max > abs_gate {
        Some(energy_to_lufs(m_max))
    } else {
        None
    };

    let lufs_i = if abs_cnt > 0 {
        let rel_gate = (abs_sum / (abs_cnt as f64)) * 0.1;
        let mut g_sum = 0.0;
        let mut g_cnt = 0usize;
        for &e in &m_energies {
            if e > abs_gate && e >= rel_gate {
                g_sum += e;
                g_cnt += 1;
            }
        }
        if g_cnt > 0 {
            Some(energy_to_lufs(g_sum / (g_cnt as f64)))
        } else {
            None
        }
    } else {
        None
    };

    let (lufs_s_max, lufs_s_min, lra_lu) = if hop_power.len() >= 30 {
        let mut st_energies = Vec::with_capacity(hop_power.len() - 29);
        let mut running: f64 = hop_power[..30].iter().sum();
        st_energies.push(running / 30.0);
        for i in 30..hop_power.len() {
            running += hop_power[i] - hop_power[i - 30];
            st_energies.push((running / 30.0).max(0.0));
        }

        let mut st_abs_sum = 0.0;
        let mut st_abs_cnt = 0usize;
        let mut s_max = f64::NEG_INFINITY;
        let mut s_min = f64::INFINITY;
        for &e in &st_energies {
            if e > abs_gate {
                st_abs_sum += e;
                st_abs_cnt += 1;
                if e > s_max {
                    s_max = e;
                }
                if e < s_min {
                    s_min = e;
                }
            }
        }

        let s_max_lufs = if s_max.is_finite() {
            Some(energy_to_lufs(s_max))
        } else {
            None
        };
        let s_min_lufs = if s_min.is_finite() {
            Some(energy_to_lufs(s_min))
        } else {
            None
        };

        let lra = if st_abs_cnt > 0 {
            let rel_gate_lra = (st_abs_sum / (st_abs_cnt as f64)) * 0.01;
            let mut gated_lufs: Vec<f64> = st_energies
                .iter()
                .copied()
                .filter(|&e| e > abs_gate && e >= rel_gate_lra)
                .map(energy_to_lufs)
                .collect();
            if gated_lufs.len() >= 2 {
                gated_lufs.sort_by(|a, b| a.total_cmp(b));
                let p10 = percentile_sorted(&gated_lufs, 0.10);
                let p95 = percentile_sorted(&gated_lufs, 0.95);
                Some((p95 - p10).max(0.0))
            } else if gated_lufs.len() == 1 {
                Some(0.0)
            } else {
                None
            }
        } else {
            None
        };

        (s_max_lufs, s_min_lufs, lra)
    } else {
        (None, None, None)
    };

    LoudnessMetrics {
        lufs_i,
        lufs_s_max,
        lufs_s_min,
        lufs_m_max,
        lra_lu,
    }
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    let idx = p * ((sorted.len() - 1) as f64);
    let lo = idx.floor() as usize;
    let hi = (lo + 1).min(sorted.len() - 1);
    let frac = idx - (lo as f64);
    sorted[lo] + (sorted[hi] - sorted[lo]) * frac
}

pub fn loudness_integrated_slice(left: &[f64], right: &[f64], sample_rate: u32) -> Option<f64> {
    measure_loudness(left, right, sample_rate).lufs_i
}
