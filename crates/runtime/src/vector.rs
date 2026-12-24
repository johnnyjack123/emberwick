//! Embedding vectors: unit length, stored as int8 with one scale per vector.
//!
//! The prototype (`spikes/embed-bench`) measured int8 per vector at the quality of
//! f32 for a quarter of the memory; a brute-force scan over 100,000 of them takes a
//! few milliseconds, so no ANN index is needed.

/// Scales `v` to unit length (cosine similarity becomes a dot product).
pub fn normalize(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
}

/// int8 with the largest component at ±127; `scale` turns them back.
pub fn quantize(v: &[f32]) -> (Vec<i8>, f32) {
    let max = v.iter().fold(0f32, |m, x| m.max(x.abs())).max(1e-12);
    let scale = max / 127.0;
    let q = v
        .iter()
        .map(|x| (x / scale).round().clamp(-127.0, 127.0) as i8)
        .collect();
    (q, scale)
}

/// The stored form: the scale as 4 little-endian bytes, then one byte per dimension.
pub fn to_blob(v: &[f32]) -> Vec<u8> {
    let (q, scale) = quantize(v);
    let mut b = Vec::with_capacity(4 + q.len());
    b.extend_from_slice(&scale.to_le_bytes());
    b.extend(q.iter().map(|&x| x as u8));
    b
}

/// Scale and components of a stored vector; `None` if it has another dimension.
pub fn from_blob(b: &[u8], dim: usize) -> Option<(f32, impl Iterator<Item = i8> + '_)> {
    if b.len() != 4 + dim {
        return None;
    }
    let scale = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    Some((scale, b[4..].iter().map(|&x| x as i8)))
}

#[cfg(test)]
pub fn dequantize(q: &[i8], scale: f32) -> Vec<f32> {
    q.iter().map(|&x| x as f32 * scale).collect()
}

/// Dot product of two int8 vectors of the same length.
pub fn dot_i8(a: &[i8], b: &[i8]) -> i32 {
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("dotprod") {
        // SAFETY: the CPU supports the feature checked above.
        return unsafe { dot_i8_dotprod(a, b) };
    }
    dot_i8_portable(a, b)
}

// Slicing each 16-byte block first removes the per-element bounds checks, which is
// what lets LLVM vectorise the widening multiply-add.
#[inline(always)]
fn dot_i8_portable(a: &[i8], b: &[i8]) -> i32 {
    let n = a.len().min(b.len());
    let mut acc = [0i32; 16];
    let blocks = n / 16;
    for c in 0..blocks {
        let (x, y) = (&a[c * 16..c * 16 + 16], &b[c * 16..c * 16 + 16]);
        for k in 0..16 {
            acc[k] += x[k] as i32 * y[k] as i32;
        }
    }
    let mut s: i32 = acc.iter().sum();
    for k in blocks * 16..n {
        s += a[k] as i32 * b[k] as i32;
    }
    s
}

/// The same loop compiled with the Armv8.4 dot-product instructions (SDOT).
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
unsafe fn dot_i8_dotprod(a: &[i8], b: &[i8]) -> i32 {
    dot_i8_portable(a, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pseudo_random(seed: u32, dim: usize) -> Vec<f32> {
        let mut x = seed.wrapping_mul(2_654_435_761).max(1);
        let mut v: Vec<f32> = (0..dim)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x % 2001) as f32 / 1000.0 - 1.0
            })
            .collect();
        normalize(&mut v);
        v
    }

    #[test]
    fn int8_round_trip_keeps_the_direction() {
        for (seed, dim) in [(1, 768), (2, 384), (3, 17)] {
            let v = pseudo_random(seed, dim);
            let blob = to_blob(&v);
            assert_eq!(blob.len(), 4 + dim);
            let (scale, q) = from_blob(&blob, dim).unwrap();
            let q: Vec<i8> = q.collect();
            let back = dequantize(&q, scale);
            let cos: f32 = v.iter().zip(&back).map(|(a, b)| a * b).sum::<f32>()
                / back.iter().map(|x| x * x).sum::<f32>().sqrt();
            assert!(cos > 0.999, "dim {dim}: cos {cos}");
            assert!(q.iter().any(|&x| x.abs() == 127), "full range used");
        }
        assert!(from_blob(&[0; 10], 768).is_none(), "wrong dimension");
    }

    #[test]
    fn int8_dot_product_ranks_like_f32() {
        let q = pseudo_random(7, 384);
        let docs: Vec<Vec<f32>> = (10..40).map(|s| pseudo_random(s, 384)).collect();
        let f32_best = docs
            .iter()
            .enumerate()
            .max_by(|a, b| {
                let da: f32 = a.1.iter().zip(&q).map(|(x, y)| x * y).sum();
                let db: f32 = b.1.iter().zip(&q).map(|(x, y)| x * y).sum();
                da.total_cmp(&db)
            })
            .unwrap()
            .0;
        let (qq, _) = quantize(&q);
        let i8_best = docs
            .iter()
            .map(|d| quantize(d))
            .enumerate()
            .max_by(|a, b| {
                let sa = dot_i8(&qq, &a.1.0) as f32 * a.1.1;
                let sb = dot_i8(&qq, &b.1.0) as f32 * b.1.1;
                sa.total_cmp(&sb)
            })
            .unwrap()
            .0;
        assert_eq!(f32_best, i8_best);
        let a: Vec<i8> = (0..37).map(|i| (i % 7 - 3) as i8).collect();
        let b: Vec<i8> = (0..37).map(|i| (i % 5 - 2) as i8).collect();
        let naive: i32 = a.iter().zip(&b).map(|(x, y)| *x as i32 * *y as i32).sum();
        assert_eq!(dot_i8(&a, &b), naive);
    }
}
