//! Response layout: per `n`-sample partition, `2n` floats = bins 0..n-1 of the 2n-point FFT of [s_(p-1), s_p], re/im interleaved.
//! No Nyquist bin: recovered from the window overlap. A last `2n`-float block starting `0xfffface1` ends the response.
//! Scale is the unnormalised FFT: inverse / 2n gives the band gains the title mix expects [inference from band gains].

pub(super) const END: u32 = 0xffff_ace1;

struct StageTwiddles {
    stride: usize,
    w1_re: Vec<f32>,
    w1_im: Vec<f32>,
    w2_re: Vec<f32>,
    w2_im: Vec<f32>,
    w3_re: Vec<f32>,
    w3_im: Vec<f32>,
}

pub(super) struct Fft {
    n: usize,
    first_radix2: bool,
    perm: Vec<u32>,
    inv_perm: Vec<u32>,
    stages: Vec<StageTwiddles>,
}

impl Fft {
    pub(super) fn new(n: usize) -> Self {
        assert!(n.is_power_of_two() && n >= 2);
        let log2 = n.trailing_zeros() as usize;
        let first_radix2 = (log2 & 1) == 1;
        let mut radices = Vec::new();
        if first_radix2 {
            radices.push(2usize);
        }
        radices.extend(std::iter::repeat_n(4usize, log2 / 2));

        let mut perm = vec![0u32; n];
        let mut inv_perm = vec![0u32; n];
        for dst in 0..n {
            let mut idx = dst;
            let mut src = 0usize;
            for &r in &radices {
                src = src * r + (idx % r);
                idx /= r;
            }
            perm[dst] = src as u32;
            inv_perm[src] = dst as u32;
        }

        let mut stages = Vec::new();
        let mut stride = if first_radix2 { 2 } else { 1 };
        while stride * 4 <= n {
            let m = stride * 4;
            let mut w1_re = Vec::with_capacity(stride);
            let mut w1_im = Vec::with_capacity(stride);
            let mut w2_re = Vec::with_capacity(stride);
            let mut w2_im = Vec::with_capacity(stride);
            let mut w3_re = Vec::with_capacity(stride);
            let mut w3_im = Vec::with_capacity(stride);
            for k in 0..stride {
                let a1 = -2.0 * std::f64::consts::PI * k as f64 / m as f64;
                let a2 = 2.0 * a1;
                let a3 = 3.0 * a1;
                w1_re.push(a1.cos() as f32);
                w1_im.push(a1.sin() as f32);
                w2_re.push(a2.cos() as f32);
                w2_im.push(a2.sin() as f32);
                w3_re.push(a3.cos() as f32);
                w3_im.push(a3.sin() as f32);
            }
            stages.push(StageTwiddles {
                stride,
                w1_re,
                w1_im,
                w2_re,
                w2_im,
                w3_re,
                w3_im,
            });
            stride *= 4;
        }

        Self {
            n,
            first_radix2,
            perm,
            inv_perm,
            stages,
        }
    }

    /// In place; `inverse` turns the twiddles around and does not scale.
    pub(super) fn run(&self, re: &mut [f32], im: &mut [f32], inverse: bool) {
        let n = self.n;
        debug_assert!(re.len() == n && im.len() == n);
        let mut tmp_re = vec![0f32; n];
        let mut tmp_im = vec![0f32; n];
        for (dst, &src) in self.perm.iter().enumerate() {
            let s = src as usize;
            tmp_re[dst] = re[s];
            tmp_im[dst] = im[s];
        }
        re.copy_from_slice(&tmp_re);
        im.copy_from_slice(&tmp_im);
        self.run_permuted(re, im, inverse);
    }

    /// Runs butterflies in place assuming `(re, im)` is already in `perm` order.
    #[inline]
    fn run_permuted(&self, re: &mut [f32], im: &mut [f32], inverse: bool) {
        let n = self.n;
        debug_assert!(re.len() == n && im.len() == n);

        if self.first_radix2 {
            let mut i = 0;
            while i < n {
                let (ar, ai) = (re[i], im[i]);
                let (br, bi) = (re[i + 1], im[i + 1]);
                re[i] = ar + br;
                im[i] = ai + bi;
                re[i + 1] = ar - br;
                im[i + 1] = ai - bi;
                i += 2;
            }
        }

        for stage in &self.stages {
            let stride = stage.stride;
            if stride == 1 {
                if inverse {
                    let mut i = 0;
                    while i < n {
                        let (r0, i0) = (re[i], im[i]);
                        let (r1, i1) = (re[i + 1], im[i + 1]);
                        let (r2, i2) = (re[i + 2], im[i + 2]);
                        let (r3, i3) = (re[i + 3], im[i + 3]);
                        let (u0r, u0i) = (r0 + r2, i0 + i2);
                        let (u1r, u1i) = (r0 - r2, i0 - i2);
                        let (u2r, u2i) = (r1 + r3, i1 + i3);
                        let (u3r, u3i) = (r1 - r3, i1 - i3);
                        re[i] = u0r + u2r;
                        im[i] = u0i + u2i;
                        re[i + 2] = u0r - u2r;
                        im[i + 2] = u0i - u2i;
                        re[i + 1] = u1r - u3i;
                        im[i + 1] = u1i + u3r;
                        re[i + 3] = u1r + u3i;
                        im[i + 3] = u1i - u3r;
                        i += 4;
                    }
                } else {
                    let mut i = 0;
                    while i < n {
                        let (r0, i0) = (re[i], im[i]);
                        let (r1, i1) = (re[i + 1], im[i + 1]);
                        let (r2, i2) = (re[i + 2], im[i + 2]);
                        let (r3, i3) = (re[i + 3], im[i + 3]);
                        let (u0r, u0i) = (r0 + r2, i0 + i2);
                        let (u1r, u1i) = (r0 - r2, i0 - i2);
                        let (u2r, u2i) = (r1 + r3, i1 + i3);
                        let (u3r, u3i) = (r1 - r3, i1 - i3);
                        re[i] = u0r + u2r;
                        im[i] = u0i + u2i;
                        re[i + 2] = u0r - u2r;
                        im[i + 2] = u0i - u2i;
                        re[i + 1] = u1r + u3i;
                        im[i + 1] = u1i - u3r;
                        re[i + 3] = u1r - u3i;
                        im[i + 3] = u1i + u3r;
                        i += 4;
                    }
                }
                continue;
            }

            #[cfg(all(
                target_arch = "x86_64",
                target_feature = "avx2",
                target_feature = "fma"
            ))]
            if stride >= 8 {
                // SAFETY: target_feature avx2+fma enabled at compile time; stride is a power of 2 >= 8.
                unsafe {
                    radix4_stage_avx2(re, im, stage, inverse);
                }
                continue;
            }

            radix4_stage_scalar(re, im, stage, inverse);
        }
    }
}

#[inline]
fn radix4_stage_scalar(re: &mut [f32], im: &mut [f32], stage: &StageTwiddles, inverse: bool) {
    let n = re.len();
    let s = stage.stride;
    let m = 4 * s;
    let sign = if inverse { -1.0f32 } else { 1.0f32 };
    let mut start = 0;
    while start < n {
        for k in 0..s {
            let (i0, i1, i2, i3) = (
                start + k,
                start + k + s,
                start + k + 2 * s,
                start + k + 3 * s,
            );
            let (t0r, t0i) = (re[i0], im[i0]);

            let (w1r, w1i) = (stage.w1_re[k], sign * stage.w1_im[k]);
            let (a1r, a1i) = (re[i1], im[i1]);
            let t1r = a1r * w1r - a1i * w1i;
            let t1i = a1r * w1i + a1i * w1r;

            let (w2r, w2i) = (stage.w2_re[k], sign * stage.w2_im[k]);
            let (a2r, a2i) = (re[i2], im[i2]);
            let t2r = a2r * w2r - a2i * w2i;
            let t2i = a2r * w2i + a2i * w2r;

            let (w3r, w3i) = (stage.w3_re[k], sign * stage.w3_im[k]);
            let (a3r, a3i) = (re[i3], im[i3]);
            let t3r = a3r * w3r - a3i * w3i;
            let t3i = a3r * w3i + a3i * w3r;

            let (u0r, u0i) = (t0r + t2r, t0i + t2i);
            let (u1r, u1i) = (t0r - t2r, t0i - t2i);
            let (u2r, u2i) = (t1r + t3r, t1i + t3i);
            let (u3r, u3i) = (t1r - t3r, t1i - t3i);

            re[i0] = u0r + u2r;
            im[i0] = u0i + u2i;
            re[i2] = u0r - u2r;
            im[i2] = u0i - u2i;
            if inverse {
                re[i1] = u1r - u3i;
                im[i1] = u1i + u3r;
                re[i3] = u1r + u3i;
                im[i3] = u1i - u3r;
            } else {
                re[i1] = u1r + u3i;
                im[i1] = u1i - u3r;
                re[i3] = u1r - u3i;
                im[i3] = u1i + u3r;
            }
        }
        start += m;
    }
}

#[cfg(all(
    target_arch = "x86_64",
    target_feature = "avx2",
    target_feature = "fma"
))]
#[target_feature(enable = "avx2,fma")]
unsafe fn radix4_stage_avx2(re: &mut [f32], im: &mut [f32], stage: &StageTwiddles, inverse: bool) {
    use std::arch::x86_64::*;

    let n = re.len();
    let s = stage.stride;
    let m = 4 * s;
    let re_ptr = re.as_mut_ptr();
    let im_ptr = im.as_mut_ptr();
    let w1r_ptr = stage.w1_re.as_ptr();
    let w1i_ptr = stage.w1_im.as_ptr();
    let w2r_ptr = stage.w2_re.as_ptr();
    let w2i_ptr = stage.w2_im.as_ptr();
    let w3r_ptr = stage.w3_re.as_ptr();
    let w3i_ptr = stage.w3_im.as_ptr();

    let mut start = 0;
    if inverse {
        while start < n {
            let mut k = 0;
            while k < s {
                let p0 = start + k;
                let p1 = p0 + s;
                let p2 = p1 + s;
                let p3 = p2 + s;
                unsafe {
                    let t0r = _mm256_loadu_ps(re_ptr.add(p0));
                    let t0i = _mm256_loadu_ps(im_ptr.add(p0));

                    let a1r = _mm256_loadu_ps(re_ptr.add(p1));
                    let a1i = _mm256_loadu_ps(im_ptr.add(p1));
                    let w1r = _mm256_loadu_ps(w1r_ptr.add(k));
                    let w1i = _mm256_loadu_ps(w1i_ptr.add(k));
                    // conj twiddle: (a1r * w1r + a1i * w1i, a1i * w1r - a1r * w1i)
                    let t1r = _mm256_fmadd_ps(a1r, w1r, _mm256_mul_ps(a1i, w1i));
                    let t1i = _mm256_fmsub_ps(a1i, w1r, _mm256_mul_ps(a1r, w1i));

                    let a2r = _mm256_loadu_ps(re_ptr.add(p2));
                    let a2i = _mm256_loadu_ps(im_ptr.add(p2));
                    let w2r = _mm256_loadu_ps(w2r_ptr.add(k));
                    let w2i = _mm256_loadu_ps(w2i_ptr.add(k));
                    let t2r = _mm256_fmadd_ps(a2r, w2r, _mm256_mul_ps(a2i, w2i));
                    let t2i = _mm256_fmsub_ps(a2i, w2r, _mm256_mul_ps(a2r, w2i));

                    let a3r = _mm256_loadu_ps(re_ptr.add(p3));
                    let a3i = _mm256_loadu_ps(im_ptr.add(p3));
                    let w3r = _mm256_loadu_ps(w3r_ptr.add(k));
                    let w3i = _mm256_loadu_ps(w3i_ptr.add(k));
                    let t3r = _mm256_fmadd_ps(a3r, w3r, _mm256_mul_ps(a3i, w3i));
                    let t3i = _mm256_fmsub_ps(a3i, w3r, _mm256_mul_ps(a3r, w3i));

                    let u0r = _mm256_add_ps(t0r, t2r);
                    let u0i = _mm256_add_ps(t0i, t2i);
                    let u1r = _mm256_sub_ps(t0r, t2r);
                    let u1i = _mm256_sub_ps(t0i, t2i);
                    let u2r = _mm256_add_ps(t1r, t3r);
                    let u2i = _mm256_add_ps(t1i, t3i);
                    let u3r = _mm256_sub_ps(t1r, t3r);
                    let u3i = _mm256_sub_ps(t1i, t3i);

                    _mm256_storeu_ps(re_ptr.add(p0), _mm256_add_ps(u0r, u2r));
                    _mm256_storeu_ps(im_ptr.add(p0), _mm256_add_ps(u0i, u2i));
                    _mm256_storeu_ps(re_ptr.add(p2), _mm256_sub_ps(u0r, u2r));
                    _mm256_storeu_ps(im_ptr.add(p2), _mm256_sub_ps(u0i, u2i));
                    _mm256_storeu_ps(re_ptr.add(p1), _mm256_sub_ps(u1r, u3i));
                    _mm256_storeu_ps(im_ptr.add(p1), _mm256_add_ps(u1i, u3r));
                    _mm256_storeu_ps(re_ptr.add(p3), _mm256_add_ps(u1r, u3i));
                    _mm256_storeu_ps(im_ptr.add(p3), _mm256_sub_ps(u1i, u3r));
                }
                k += 8;
            }
            start += m;
        }
    } else {
        while start < n {
            let mut k = 0;
            while k < s {
                let p0 = start + k;
                let p1 = p0 + s;
                let p2 = p1 + s;
                let p3 = p2 + s;
                unsafe {
                    let t0r = _mm256_loadu_ps(re_ptr.add(p0));
                    let t0i = _mm256_loadu_ps(im_ptr.add(p0));

                    let a1r = _mm256_loadu_ps(re_ptr.add(p1));
                    let a1i = _mm256_loadu_ps(im_ptr.add(p1));
                    let w1r = _mm256_loadu_ps(w1r_ptr.add(k));
                    let w1i = _mm256_loadu_ps(w1i_ptr.add(k));
                    let t1r = _mm256_fmsub_ps(a1r, w1r, _mm256_mul_ps(a1i, w1i));
                    let t1i = _mm256_fmadd_ps(a1r, w1i, _mm256_mul_ps(a1i, w1r));

                    let a2r = _mm256_loadu_ps(re_ptr.add(p2));
                    let a2i = _mm256_loadu_ps(im_ptr.add(p2));
                    let w2r = _mm256_loadu_ps(w2r_ptr.add(k));
                    let w2i = _mm256_loadu_ps(w2i_ptr.add(k));
                    let t2r = _mm256_fmsub_ps(a2r, w2r, _mm256_mul_ps(a2i, w2i));
                    let t2i = _mm256_fmadd_ps(a2r, w2i, _mm256_mul_ps(a2i, w2r));

                    let a3r = _mm256_loadu_ps(re_ptr.add(p3));
                    let a3i = _mm256_loadu_ps(im_ptr.add(p3));
                    let w3r = _mm256_loadu_ps(w3r_ptr.add(k));
                    let w3i = _mm256_loadu_ps(w3i_ptr.add(k));
                    let t3r = _mm256_fmsub_ps(a3r, w3r, _mm256_mul_ps(a3i, w3i));
                    let t3i = _mm256_fmadd_ps(a3r, w3i, _mm256_mul_ps(a3i, w3r));

                    let u0r = _mm256_add_ps(t0r, t2r);
                    let u0i = _mm256_add_ps(t0i, t2i);
                    let u1r = _mm256_sub_ps(t0r, t2r);
                    let u1i = _mm256_sub_ps(t0i, t2i);
                    let u2r = _mm256_add_ps(t1r, t3r);
                    let u2i = _mm256_add_ps(t1i, t3i);
                    let u3r = _mm256_sub_ps(t1r, t3r);
                    let u3i = _mm256_sub_ps(t1i, t3i);

                    _mm256_storeu_ps(re_ptr.add(p0), _mm256_add_ps(u0r, u2r));
                    _mm256_storeu_ps(im_ptr.add(p0), _mm256_add_ps(u0i, u2i));
                    _mm256_storeu_ps(re_ptr.add(p2), _mm256_sub_ps(u0r, u2r));
                    _mm256_storeu_ps(im_ptr.add(p2), _mm256_sub_ps(u0i, u2i));
                    _mm256_storeu_ps(re_ptr.add(p1), _mm256_add_ps(u1r, u3i));
                    _mm256_storeu_ps(im_ptr.add(p1), _mm256_sub_ps(u1i, u3r));
                    _mm256_storeu_ps(re_ptr.add(p3), _mm256_sub_ps(u1r, u3i));
                    _mm256_storeu_ps(im_ptr.add(p3), _mm256_add_ps(u1i, u3r));
                }
                k += 8;
            }
            start += m;
        }
    }
}

/// Packed spectra of length `block`: `re[0]` is DC, `im[0]` is Nyquist, `re[k], im[k]` is bin `k`.
struct Rfft {
    block: usize,
    cfft: Fft,
    tw_re: Vec<f32>,
    tw_im: Vec<f32>,
}

impl Rfft {
    fn new(block: usize) -> Self {
        assert!(block.is_power_of_two() && block >= 2);
        let half = block / 2;
        let mut tw_re = Vec::with_capacity(half + 1);
        let mut tw_im = Vec::with_capacity(half + 1);
        for k in 0..=half {
            let angle = -std::f64::consts::PI * k as f64 / block as f64;
            tw_re.push(angle.cos() as f32);
            tw_im.push(angle.sin() as f32);
        }
        Self {
            block,
            cfft: Fft::new(block),
            tw_re,
            tw_im,
        }
    }

    fn forward(&self, first: &[f32], second: &[f32], out_re: &mut [f32], out_im: &mut [f32]) {
        let m = self.block;
        let half = m / 2;
        debug_assert!(first.len() == m && second.len() == m);
        debug_assert!(out_re.len() == m && out_im.len() == m);

        for (dst, &src) in self.cfft.perm.iter().enumerate() {
            let t = src as usize;
            if t < half {
                let idx = 2 * t;
                out_re[dst] = first[idx];
                out_im[dst] = first[idx + 1];
            } else {
                let idx = 2 * (t - half);
                out_re[dst] = second[idx];
                out_im[dst] = second[idx + 1];
            }
        }

        self.cfft.run_permuted(out_re, out_im, false);

        let (z0r, z0i) = (out_re[0], out_im[0]);
        out_re[0] = z0r + z0i;
        out_im[0] = z0r - z0i;

        for k in 1..half {
            let j = m - k;
            let (ar, ai) = (out_re[k], out_im[k]);
            let (br, bi) = (out_re[j], out_im[j]);
            let er = 0.5 * (ar + br);
            let ei = 0.5 * (ai - bi);
            let or = 0.5 * (ai + bi);
            let oi = 0.5 * (br - ar);
            let (wr, wi) = (self.tw_re[k], self.tw_im[k]);
            let tr = or * wr - oi * wi;
            let ti = or * wi + oi * wr;
            out_re[k] = er + tr;
            out_im[k] = ei + ti;
            out_re[j] = er - tr;
            out_im[j] = ti - ei;
        }
        out_im[half] = -out_im[half];
    }

    /// Inverse real FFT of packed spectrum `(in_re, in_im)` using scratch `(work_re, work_im)`,
    /// writing the second half (samples `block..2*block`, scaled by `1 / (2 * block)`) into `output`.
    fn inverse_second_half(
        &self,
        in_re: &[f32],
        in_im: &[f32],
        work_re: &mut [f32],
        work_im: &mut [f32],
        output: &mut [f32],
    ) {
        let m = self.block;
        let half = m / 2;
        debug_assert!(in_re.len() == m && in_im.len() == m);
        debug_assert!(work_re.len() == m && work_im.len() == m && output.len() == m);

        let inv_perm = &self.cfft.inv_perm;
        let half_scale = 0.5 / m as f32;

        let p0 = inv_perm[0] as usize;
        let (dc, nyq) = (in_re[0], in_im[0]);
        work_re[p0] = (dc + nyq) * half_scale;
        work_im[p0] = (dc - nyq) * half_scale;

        for k in 1..half {
            let j = m - k;
            let (ar, ai) = (in_re[k], in_im[k]);
            let (br, bi) = (in_re[j], in_im[j]);
            let er = (ar + br) * half_scale;
            let ei = (ai - bi) * half_scale;
            let dr = (ar - br) * half_scale;
            let di = (ai + bi) * half_scale;
            let (wr, wi) = (self.tw_re[k], self.tw_im[k]);
            let or = dr * wr + di * wi;
            let oi = di * wr - dr * wi;
            let pk = inv_perm[k] as usize;
            let pj = inv_perm[j] as usize;
            work_re[pk] = er - oi;
            work_im[pk] = ei + or;
            work_re[pj] = er + oi;
            work_im[pj] = or - ei;
        }
        let ph = inv_perm[half] as usize;
        let scale = 1.0 / m as f32;
        work_re[ph] = in_re[half] * scale;
        work_im[ph] = -in_im[half] * scale;

        self.cfft.run_permuted(work_re, work_im, true);

        for (k, chunk) in output.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            chunk[0] = work_re[half + k];
            chunk[1] = work_im[half + k];
        }
    }
}

pub(super) fn response(ir: &[f32], block: usize, fft: &Fft) -> Option<Vec<f32>> {
    let stored = 2 * block;
    if fft.n != stored || ir.len() < stored || !ir.len().is_multiple_of(stored) {
        return None;
    }
    let end = ir.len() - stored;
    if ir[end].to_bits() != END || ir[..end].iter().any(|f| !f.is_finite()) {
        return None;
    }
    let (mut re, mut im) = (vec![0f32; stored], vec![0f32; stored]);
    let mut samples: Vec<f32> = Vec::with_capacity(end / 2);
    for (p, part) in ir[..end].chunks_exact(stored).enumerate() {
        re.fill(0.0);
        im.fill(0.0);
        for k in 0..block {
            re[k] = part[2 * k];
            im[k] = part[2 * k + 1];
        }
        for k in 1..block {
            re[stored - k] = re[k];
            im[stored - k] = -im[k];
        }
        fft.run(&mut re, &mut im, true);
        let scale = 1.0 / stored as f32;
        // The left-out Nyquist bin adds `a * (-1)^t` to the window: the `a`
        // that best makes its first half the previous window's second half.
        let previous = (p > 0).then(|| &samples[samples.len() - block..]);
        let mut fit = 0f64;
        for (t, x) in re[..block].iter().enumerate() {
            let want = previous.map_or(0.0, |prev| prev[t]);
            let sign = if t % 2 == 0 { 1.0 } else { -1.0 };
            fit += f64::from(x * scale - want) * sign;
        }
        let a = (-fit / block as f64) as f32;
        samples.extend(re[block..].iter().enumerate().map(|(t, s)| {
            let sign = if (block + t).is_multiple_of(2) { 1.0 } else { -1.0 };
            s * scale + a * sign
        }));
    }
    let last = samples.iter().rposition(|s| *s != 0.0).map_or(0, |i| i + 1);
    samples.truncate(last.div_ceil(block) * block);
    Some(samples)
}

#[inline]
fn is_all_zero(samples: &[f32]) -> bool {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    if samples.len() >= 32 {
        // SAFETY: target_feature avx2 enabled at compile time.
        return unsafe { is_all_zero_avx2(samples) };
    }
    samples.iter().all(|&s| s == 0.0)
}

#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
#[target_feature(enable = "avx2")]
unsafe fn is_all_zero_avx2(samples: &[f32]) -> bool {
    use std::arch::x86_64::*;
    let mask = _mm256_set1_epi32(0x7fff_ffff_u32 as i32);
    let mut acc0 = _mm256_setzero_si256();
    let mut acc1 = _mm256_setzero_si256();
    let ptr = samples.as_ptr().cast::<__m256i>();
    let n = samples.len();
    let mut i = 0;
    while i + 16 <= n {
        unsafe {
            let v0 = _mm256_and_si256(_mm256_loadu_si256(ptr.add(i / 8)), mask);
            let v1 = _mm256_and_si256(_mm256_loadu_si256(ptr.add(i / 8 + 1)), mask);
            acc0 = _mm256_or_si256(acc0, v0);
            acc1 = _mm256_or_si256(acc1, v1);
        }
        i += 16;
    }
    let acc = _mm256_or_si256(acc0, acc1);
    if _mm256_testz_si256(acc, acc) == 0 {
        return false;
    }
    samples[i..].iter().all(|&s| s == 0.0)
}

pub(super) struct Convolver {
    block: usize,
    rfft: Rfft,
    part_count: usize,
    /// Flat SOA partition spectra: `part_count * block` floats each (DC in `re[0]`, Nyquist in `im[0]`).
    parts_re: Vec<f32>,
    parts_im: Vec<f32>,
    parts_nonzero: Vec<bool>,
    /// Flat SOA input delay-line spectra: `max(part_count, 1) * block` floats each.
    inputs_re: Vec<f32>,
    inputs_im: Vec<f32>,
    inputs_nonzero: Vec<bool>,
    active_inputs: usize,
    newest: usize,
    previous: Vec<f32>,
    prev_is_zero: bool,
    input_scratch: Vec<f32>,
    work_re: Vec<f32>,
    work_im: Vec<f32>,
    sum_re: Vec<f32>,
    sum_im: Vec<f32>,
    active_pairs: Vec<(usize, usize)>,
}

impl Convolver {
    pub(super) fn new(response: &[f32], block: usize, _fft: Fft) -> Self {
        let rfft = Rfft::new(block);
        let part_count = response.len().div_ceil(block);
        let mut parts_re = vec![0f32; part_count * block];
        let mut parts_im = vec![0f32; part_count * block];
        let mut parts_nonzero = vec![false; part_count];
        let zeros = vec![0f32; block];
        let mut padded = vec![0f32; block];

        for (p, samples) in response.chunks(block).enumerate() {
            if is_all_zero(samples) {
                continue;
            }
            parts_nonzero[p] = true;
            let off = p * block;
            if samples.len() == block {
                rfft.forward(
                    samples,
                    &zeros,
                    &mut parts_re[off..off + block],
                    &mut parts_im[off..off + block],
                );
            } else {
                padded.fill(0.0);
                padded[..samples.len()].copy_from_slice(samples);
                rfft.forward(
                    &padded,
                    &zeros,
                    &mut parts_re[off..off + block],
                    &mut parts_im[off..off + block],
                );
            }
        }

        let slots = part_count.max(1);
        Self {
            block,
            rfft,
            part_count,
            parts_re,
            parts_im,
            parts_nonzero,
            inputs_re: vec![0f32; slots * block],
            inputs_im: vec![0f32; slots * block],
            inputs_nonzero: vec![false; slots],
            active_inputs: 0,
            newest: 0,
            previous: vec![0f32; block],
            prev_is_zero: true,
            input_scratch: vec![0f32; block],
            work_re: vec![0f32; block],
            work_im: vec![0f32; block],
            sum_re: vec![0f32; block],
            sum_im: vec![0f32; block],
            active_pairs: Vec::with_capacity(part_count),
        }
    }

    pub(super) fn partitions(&self) -> usize {
        self.part_count
    }

    /// Copy of the input block, since the title may pass one buffer for input and output.
    pub(super) fn input_scratch_mut(&mut self) -> &mut [f32] {
        &mut self.input_scratch
    }

    /// Writes to `output` when present, else only updates the delay line so later blocks keep the tail.
    pub(super) fn process_scratch(&mut self, output: Option<&mut [f32]>) {
        let block = self.block;
        let ptr = self.input_scratch.as_ptr();
        // SAFETY: `input_scratch` has length `block` and `process_inner` never mutates it.
        let input = unsafe { std::slice::from_raw_parts(ptr, block) };
        self.process_inner(input, output);
    }

    #[cfg(test)]
    pub(super) fn process(&mut self, input: &[f32], output: &mut [f32]) {
        self.process_inner(input, Some(output));
    }

    fn process_inner(&mut self, input: &[f32], output: Option<&mut [f32]>) {
        let block = self.block;
        debug_assert!(input.len() == block);
        if let Some(out) = output.as_ref() {
            debug_assert!(out.len() == block);
        }
        if self.part_count == 0 {
            if let Some(out) = output {
                out.fill(0.0);
            }
            return;
        }

        let input_is_zero = is_all_zero(input);
        let count = self.inputs_nonzero.len();
        self.newest = (self.newest + 1) % count;
        if self.inputs_nonzero[self.newest] {
            self.active_inputs -= 1;
        }

        if self.prev_is_zero && input_is_zero {
            self.inputs_nonzero[self.newest] = false;
        } else {
            let off = self.newest * block;
            self.rfft.forward(
                &self.previous,
                input,
                &mut self.inputs_re[off..off + block],
                &mut self.inputs_im[off..off + block],
            );
            self.inputs_nonzero[self.newest] = true;
            self.active_inputs += 1;
            if input_is_zero {
                self.previous.fill(0.0);
                self.prev_is_zero = true;
            } else {
                self.previous.copy_from_slice(input);
                self.prev_is_zero = false;
            }
        }

        let Some(output) = output else {
            return;
        };

        if self.active_inputs == 0 {
            output.fill(0.0);
            return;
        }

        self.active_pairs.clear();
        for late in 0..self.part_count {
            if !self.parts_nonzero[late] {
                continue;
            }
            let slot = (self.newest + count - late) % count;
            if !self.inputs_nonzero[slot] {
                continue;
            }
            self.active_pairs.push((late * block, slot * block));
        }

        if self.active_pairs.is_empty() {
            output.fill(0.0);
            return;
        }

        #[cfg(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            target_feature = "fma"
        ))]
        if block >= 32 {
            // SAFETY: target_feature avx2+fma enabled at compile time; block is power of 2 >= 32.
            unsafe {
                mac_tiled_avx2(
                    &self.parts_re,
                    &self.parts_im,
                    &self.inputs_re,
                    &self.inputs_im,
                    &self.active_pairs,
                    &mut self.sum_re,
                    &mut self.sum_im,
                    block,
                );
            }
        } else {
            mac_scalar(
                &self.parts_re,
                &self.parts_im,
                &self.inputs_re,
                &self.inputs_im,
                &self.active_pairs,
                &mut self.sum_re,
                &mut self.sum_im,
                block,
            );
        }

        #[cfg(not(all(
            target_arch = "x86_64",
            target_feature = "avx2",
            target_feature = "fma"
        )))]
        mac_scalar(
            &self.parts_re,
            &self.parts_im,
            &self.inputs_re,
            &self.inputs_im,
            &self.active_pairs,
            &mut self.sum_re,
            &mut self.sum_im,
            block,
        );

        self.rfft.inverse_second_half(
            &self.sum_re,
            &self.sum_im,
            &mut self.work_re,
            &mut self.work_im,
            output,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn mac_scalar(
    parts_re: &[f32],
    parts_im: &[f32],
    inputs_re: &[f32],
    inputs_im: &[f32],
    pairs: &[(usize, usize)],
    sum_re: &mut [f32],
    sum_im: &mut [f32],
    block: usize,
) {
    sum_re.fill(0.0);
    sum_im.fill(0.0);
    let mut dc = 0.0f32;
    let mut nyq = 0.0f32;
    for &(p_off, x_off) in pairs {
        let hr = &parts_re[p_off..p_off + block];
        let hi = &parts_im[p_off..p_off + block];
        let xr = &inputs_re[x_off..x_off + block];
        let xi = &inputs_im[x_off..x_off + block];
        dc += xr[0] * hr[0];
        nyq += xi[0] * hi[0];
        for k in 1..block {
            sum_re[k] += xr[k] * hr[k] - xi[k] * hi[k];
            sum_im[k] += xr[k] * hi[k] + xi[k] * hr[k];
        }
    }
    sum_re[0] = dc;
    sum_im[0] = nyq;
}

#[cfg(all(
    target_arch = "x86_64",
    target_feature = "avx2",
    target_feature = "fma"
))]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn mac_tiled_avx2(
    parts_re: &[f32],
    parts_im: &[f32],
    inputs_re: &[f32],
    inputs_im: &[f32],
    pairs: &[(usize, usize)],
    sum_re: &mut [f32],
    sum_im: &mut [f32],
    block: usize,
) {
    use std::arch::x86_64::*;

    let pr = parts_re.as_ptr();
    let pi = parts_im.as_ptr();
    let xr_base = inputs_re.as_ptr();
    let xi_base = inputs_im.as_ptr();
    let sr = sum_re.as_mut_ptr();
    let si = sum_im.as_mut_ptr();

    // Two partitions per pass keep sequential prefetching saturated within L1/L2 stream limits.
    let mut p_idx = 0;
    if pairs.len() >= 2 {
        let (p0, x0) = pairs[0];
        let (p1, x1) = pairs[1];
        let mut b = 0;
        while b < block {
            unsafe {
                let (hr0, hi0, xr0, xi0) = (
                    _mm256_loadu_ps(pr.add(p0 + b)),
                    _mm256_loadu_ps(pi.add(p0 + b)),
                    _mm256_loadu_ps(xr_base.add(x0 + b)),
                    _mm256_loadu_ps(xi_base.add(x0 + b)),
                );
                let mut yr = _mm256_mul_ps(xr0, hr0);
                let mut yi = _mm256_mul_ps(xr0, hi0);
                yr = _mm256_fnmadd_ps(xi0, hi0, yr);
                yi = _mm256_fmadd_ps(xi0, hr0, yi);

                let (hr1, hi1, xr1, xi1) = (
                    _mm256_loadu_ps(pr.add(p1 + b)),
                    _mm256_loadu_ps(pi.add(p1 + b)),
                    _mm256_loadu_ps(xr_base.add(x1 + b)),
                    _mm256_loadu_ps(xi_base.add(x1 + b)),
                );
                yr = _mm256_fmadd_ps(xr1, hr1, yr);
                yi = _mm256_fmadd_ps(xr1, hi1, yi);
                yr = _mm256_fnmadd_ps(xi1, hi1, yr);
                yi = _mm256_fmadd_ps(xi1, hr1, yi);

                _mm256_storeu_ps(sr.add(b), yr);
                _mm256_storeu_ps(si.add(b), yi);
            }
            b += 8;
        }
        p_idx = 2;
    } else {
        sum_re.fill(0.0);
        sum_im.fill(0.0);
    }

    while p_idx + 2 <= pairs.len() {
        let (p0, x0) = pairs[p_idx];
        let (p1, x1) = pairs[p_idx + 1];
        let mut b = 0;
        while b < block {
            unsafe {
                let mut yr = _mm256_loadu_ps(sr.add(b));
                let mut yi = _mm256_loadu_ps(si.add(b));

                let (hr0, hi0, xr0, xi0) = (
                    _mm256_loadu_ps(pr.add(p0 + b)),
                    _mm256_loadu_ps(pi.add(p0 + b)),
                    _mm256_loadu_ps(xr_base.add(x0 + b)),
                    _mm256_loadu_ps(xi_base.add(x0 + b)),
                );
                yr = _mm256_fmadd_ps(xr0, hr0, yr);
                yi = _mm256_fmadd_ps(xr0, hi0, yi);
                yr = _mm256_fnmadd_ps(xi0, hi0, yr);
                yi = _mm256_fmadd_ps(xi0, hr0, yi);

                let (hr1, hi1, xr1, xi1) = (
                    _mm256_loadu_ps(pr.add(p1 + b)),
                    _mm256_loadu_ps(pi.add(p1 + b)),
                    _mm256_loadu_ps(xr_base.add(x1 + b)),
                    _mm256_loadu_ps(xi_base.add(x1 + b)),
                );
                yr = _mm256_fmadd_ps(xr1, hr1, yr);
                yi = _mm256_fmadd_ps(xr1, hi1, yi);
                yr = _mm256_fnmadd_ps(xi1, hi1, yr);
                yi = _mm256_fmadd_ps(xi1, hr1, yi);

                _mm256_storeu_ps(sr.add(b), yr);
                _mm256_storeu_ps(si.add(b), yi);
            }
            b += 8;
        }
        p_idx += 2;
    }

    while p_idx < pairs.len() {
        let (p0, x0) = pairs[p_idx];
        let mut b = 0;
        while b < block {
            unsafe {
                let mut yr = _mm256_loadu_ps(sr.add(b));
                let mut yi = _mm256_loadu_ps(si.add(b));
                let (hr0, hi0, xr0, xi0) = (
                    _mm256_loadu_ps(pr.add(p0 + b)),
                    _mm256_loadu_ps(pi.add(p0 + b)),
                    _mm256_loadu_ps(xr_base.add(x0 + b)),
                    _mm256_loadu_ps(xi_base.add(x0 + b)),
                );
                yr = _mm256_fmadd_ps(xr0, hr0, yr);
                yi = _mm256_fmadd_ps(xr0, hi0, yi);
                yr = _mm256_fnmadd_ps(xi0, hi0, yr);
                yi = _mm256_fmadd_ps(xi0, hr0, yi);
                _mm256_storeu_ps(sr.add(b), yr);
                _mm256_storeu_ps(si.add(b), yi);
            }
            b += 8;
        }
        p_idx += 1;
    }

    let mut dc = 0.0f32;
    let mut nyq = 0.0f32;
    for &(p_off, x_off) in pairs {
        unsafe {
            dc = (*xr_base.add(x_off)).mul_add(*pr.add(p_off), dc);
            nyq = (*xi_base.add(x_off)).mul_add(*pi.add(p_off), nyq);
        }
    }
    sum_re[0] = dc;
    sum_im[0] = nyq;
}

#[cfg(test)]
pub(super) fn stored(h: &[f32], block: usize) -> Vec<f32> {
    let fft = Fft::new(2 * block);
    let parts = h.len().div_ceil(block);
    let mut padded = vec![0f32; (parts + 1) * block];
    padded[block..block + h.len()].copy_from_slice(h);
    let mut out = Vec::new();
    for p in 0..parts {
        let mut re = padded[p * block..(p + 2) * block].to_vec();
        let mut im = vec![0f32; 2 * block];
        fft.run(&mut re, &mut im, false);
        for k in 0..block {
            out.push(re[k]);
            out.push(if k == 0 { 0.0 } else { im[k] });
        }
    }
    let mut end = vec![0f32; 2 * block];
    end[0] = f32::from_bits(END);
    end[1] = f32::from_bits(((parts as u32) << 16) | 0x20);
    out.extend(end);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, seed: u32) -> Vec<f32> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x as f32 / u32::MAX as f32) * 2.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn a_response_of_103_partitions_comes_back_whole_from_an_impulse() {
        let block = 32;
        let h: Vec<f32> = noise(103 * block, 9).iter().map(|s| s * 0.25).collect();
        let mut conv = Convolver::new(&h, block, Fft::new(2 * block));
        let (mut x, mut y) = (vec![0f32; block], vec![0f32; block]);
        x[0] = 1.0;
        for (p, part) in h.chunks(block).enumerate() {
            conv.process(&x, &mut y);
            x[0] = 0.0;
            for (n, (got, want)) in y.iter().zip(part).enumerate() {
                assert!((got - want).abs() < 1e-3, "partition {p} sample {n}: {got} against {want}");
            }
        }
    }

    #[test]
    fn the_fft_and_its_inverse_give_back_the_input() {
        for n in [16usize, 32, 64, 512, 1024, 2048] {
            let fft = Fft::new(n);
            let x = noise(n, 7);
            let (mut re, mut im) = (x.clone(), vec![0f32; n]);
            fft.run(&mut re, &mut im, false);
            assert!(
                (re[0] - x.iter().sum::<f32>()).abs() < 1e-3,
                "n={n}: dc mismatch"
            );
            fft.run(&mut re, &mut im, true);
            for (a, b) in re.iter().zip(&x) {
                assert!((a / n as f32 - b).abs() < 1e-4, "n={n}: inv mismatch");
            }
        }
    }

    #[test]
    fn a_response_comes_back_from_the_coprocessor_layout() {
        let block = 64;
        let h: Vec<f32> = noise(224, 3)
            .iter()
            .enumerate()
            .map(|(i, s)| s * (-(i as f32) / 60.0).exp())
            .collect();
        let floats = stored(&h, block);
        let back = response(&floats, block, &Fft::new(2 * block)).unwrap();
        assert_eq!(back.len(), 256);
        let err: f32 = back
            .iter()
            .zip(&h)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(err < 1e-4, "largest error {err}");
        assert!(back[224..].iter().all(|s| s.abs() < 1e-4));
        assert!(
            response(
                &floats[..floats.len() - 2 * block],
                block,
                &Fft::new(2 * block)
            )
            .is_none()
        );
    }

    #[test]
    fn a_response_at_nyquist_comes_back_whole() {
        let block = 64;
        let h: Vec<f32> = (0..160)
            .map(|i| if i % 2 == 0 { 1.0 } else { -1.0 })
            .collect();
        let back = response(&stored(&h, block), block, &Fft::new(2 * block)).unwrap();
        assert_eq!(back.len(), 192);
        let err = back
            .iter()
            .zip(&h)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(err < 1e-4, "largest error {err}");
        assert!(back[160..].iter().all(|s| s.abs() < 1e-4));
    }

    #[test]
    fn blocks_convolve_as_a_direct_convolution_does() {
        for block in [32usize, 64, 512, 1024] {
            let h_len = block * 3 + block / 2;
            let h: Vec<f32> = noise(h_len, 11).iter().map(|s| s * 0.25).collect();
            let x = noise(block * 6, 5);
            let mut conv = Convolver::new(&h, block, Fft::new(2 * block));
            assert_eq!(conv.partitions(), 4);
            let mut y = vec![0f32; x.len()];
            for (i, o) in x.chunks(block).zip(y.chunks_mut(block)) {
                conv.process(i, o);
            }
            let mut max_err = 0.0f32;
            let mut sig_pow = 0.0f64;
            let mut err_pow = 0.0f64;
            let step = if block <= 64 { 1 } else { 17 };
            for n in (0..x.len()).step_by(step) {
                let want: f32 = (0..=n.min(h.len() - 1)).map(|k| h[k] * x[n - k]).sum();
                let diff = (y[n] - want).abs();
                max_err = max_err.max(diff);
                sig_pow += f64::from(want) * f64::from(want);
                err_pow += f64::from(diff) * f64::from(diff);
                assert!(
                    diff < 1e-3,
                    "block={block} sample {n}: {} against {want} (diff {diff})",
                    y[n]
                );
            }
            let snr_db = 10.0 * (sig_pow / err_pow.max(1e-30)).log10();
            assert!(
                snr_db > 110.0,
                "block={block}: SNR {snr_db:.1} dB, max_err {max_err:.2e}"
            );
        }
    }

}
