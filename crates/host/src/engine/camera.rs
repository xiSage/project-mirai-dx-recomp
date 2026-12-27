//! Camera and materials share 0x4166B4. Constrain the sample time only at a hard cut in the
//! camera position track; the rest of the time the game evaluates with the original fractional
//! frame. Reads only the current animation resource and does not wait for the next picture.

use crate::mem::Memory;

// CANM and DICT pointers are relative to the field holding the offset. Track only within the
// same mapping; on an unrecognized resource or curve encoding, hand back the original sampler.
struct Animation<'a>(&'a [u8]);

impl Animation<'_> {
    fn word(&self, at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(self.0.get(at..at + 4)?.try_into().ok()?))
    }

    fn relative(&self, at: usize) -> Option<usize> {
        let offset = self.word(at)? as i32;
        let pos = at.checked_add_signed(offset as isize)?;
        (offset != 0 && pos < self.0.len()).then_some(pos)
    }

    fn camera_transform(&self, base: usize) -> Option<usize> {
        if self.0.get(base..base + 4)? != b"CANM"
            || !self
                .0
                .get(self.relative(base + 12)?..)?
                .starts_with(b"CameraAnimation\0")
        {
            return None;
        }
        let dict = self.relative(base + 0x1c)?;
        if self.0.get(dict..dict + 4)? != b"DICT" {
            return None;
        }
        for i in 0..self.word(dict + 8)?.min(32) as usize {
            let track = self.relative(dict + 0x28 + 16 * i)?;
            if self.word(track + 8)? == 5 {
                return Some(track);
            }
        }
        None
    }

    fn position_keys(&self, at: usize) -> Option<&[[u8; 16]]> {
        let curve = self.relative(at)?;
        // 0x26BD30: single-segment curve; a segment holds uncompressed time, value and two
        // tangents.
        if self.word(curve + 12)? != 4 {
            return None;
        }
        let segment = self.relative(curve + 20)?;
        if self.word(segment)? != 0 || self.word(segment + 8)? != 8 {
            return None;
        }
        let count = self.word(segment + 12)? as usize;
        self.0.get(segment + 20..)?.as_chunks::<16>().0.get(..count)
    }
}

fn near_cut(keys: &[[u8; 16]], frame: f32) -> bool {
    let time = |key: &[u8; 16]| f32::from_le_bytes(key[0..4].try_into().unwrap());
    let value = |key: &[u8; 16]| f32::from_le_bytes(key[4..8].try_into().unwrap());
    // A hard cut appears as a large displacement between two adjacent frames. The frame on each
    // side can also overshoot the endpoint because the tangent is too steep. Compare
    // neighboring-cell speeds so a normal fast pan is not mistaken for a cut.
    let first = keys.partition_point(|key| time(key) < frame - 2.0);
    keys[first..]
        .windows(4)
        .take_while(|w| time(&w[0]) <= frame)
        .any(|w| {
            let start = time(&w[1]);
            let jump = (value(&w[2]) - value(&w[1])).abs();
            let before = (value(&w[1]) - value(&w[0])).abs();
            let after = (value(&w[3]) - value(&w[2])).abs();
            time(&w[0]) == start - 1.0
                && time(&w[2]) == start + 1.0
                && time(&w[3]) == start + 2.0
                && (start - 1.0..start + 2.0).contains(&frame)
                && jump > 0.5
                && jump > 4.0 * before.max(after)
        })
}

pub(super) fn sample(memory: &Memory, resource: u32, time: f32) -> f32 {
    if !time.is_finite() || time <= 0.0 || time.fract() == 0.0 {
        return time;
    }
    let Some(region) = memory.region_at(resource) else {
        return time;
    };
    let anim = Animation(&region.bytes);
    let Some(track) = anim.camera_transform((resource - region.base) as usize) else {
        return time;
    };
    // Camera position, orientation and field of view must cut together. All channels query the
    // same Transform.
    if [0x28, 0x2c, 0x30].into_iter().any(|axis| {
        anim.position_keys(track + axis)
            .is_some_and(|keys| near_cut(keys, time.floor()))
    }) {
        time.floor()
    } else {
        time
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn animation(values: [f32; 4]) -> Memory {
        let mut data = vec![0; 4096];
        data[..4].copy_from_slice(b"CANM");
        data[0x20..0x30].copy_from_slice(b"CameraAnimation\0");
        data[0x40..0x44].copy_from_slice(b"DICT");
        // Fill only the Z axis; verifies that the other channels of the same shot also use it to
        // detect the cut.
        for (at, word) in [
            (12, 0x14u32),
            (0x1c, 0x24),
            (0x48, 1),
            (0x68, 0x18),
            (0x88, 5),
            (0xb0, 0x10),
            (0xcc, 4),
            (0xd4, 4),
            (0xe0, 8),
            (0xe4, 4),
        ] {
            data[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
        for (i, value) in values.into_iter().enumerate() {
            let at = 0xec + i * 16;
            data[at..at + 4].copy_from_slice(&(89.0 + i as f32).to_le_bytes());
            data[at + 4..at + 8].copy_from_slice(&value.to_le_bytes());
        }
        let mut memory = Memory::new();
        memory.map("camera", 0x1000, data, true);
        memory
    }

    #[test]
    fn a_cut_guards_both_tangents_but_not_the_rest_of_the_shot() {
        let memory = animation([45.22, 45.28, 6.0, 6.0]);
        for t in [89.25_f32, 90.5, 90.75, 91.5] {
            assert_eq!(sample(&memory, 0x1000, t), t.floor());
        }
        for t in [88.75, 91.0, 92.25, 205.5] {
            assert_eq!(sample(&memory, 0x1000, t), t);
        }
    }

    #[test]
    fn fast_pan_and_unknown_data_preserve_the_original_time() {
        let mut memory = animation([1.0, 4.0, 7.0, 10.0]);
        assert_eq!(sample(&memory, 0x1000, 90.5), 90.5);
        memory.write_u32(0, 0x10b0, u32::MAX / 2);
        assert_eq!(sample(&memory, 0x1000, 90.5), 90.5);
        assert_eq!(sample(&memory, 0x1ffe, 90.5), 90.5);
        assert_eq!(sample(&memory, 0, 90.5), 90.5);
    }
}
