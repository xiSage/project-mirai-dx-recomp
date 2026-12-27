//! VFPv2 register state, the instruction execution lives in `zakuro-interp`

/// flush to zero
const FPSCR_FZ: u32 = 1 << 24;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Vfp {
    /// s0 to s31 as raw bits, dN sits in s(2N) (low word) and s(2N+1)
    pub regs: [u32; 32],
    pub fpscr: u32,
    /// FPEXC, bit 30 is EN, the kernel sets it b4 a thread uses VFP
    pub fpexc: u32,
}

impl Default for Vfp {
    fn default() -> Self {
        Self::new()
    }
}

impl Vfp {
    pub fn new() -> Vfp {
        Vfp {
            regs: [0; 32],
            fpscr: 0,
            fpexc: 1 << 30,
        }
    }

    #[inline(always)]
    pub fn get_f32(&self, index: usize) -> f32 {
        f32::from_bits(self.regs[index & 31])
    }

    #[inline(always)]
    pub fn set_f32(&mut self, index: usize, value: f32) {
        self.regs[index & 31] = self.flush(value).to_bits();
    }

    #[inline(always)]
    pub fn get_f64(&self, index: usize) -> f64 {
        let lo = self.regs[(index * 2) & 31] as u64;
        let hi = self.regs[(index * 2 + 1) & 31] as u64;
        f64::from_bits((hi << 32) | lo)
    }

    #[inline(always)]
    pub fn set_f64(&mut self, index: usize, value: f64) {
        let value = self.flush_f64(value);
        let bits = value.to_bits();
        self.regs[(index * 2) & 31] = bits as u32;
        self.regs[(index * 2 + 1) & 31] = (bits >> 32) as u32;
    }

    /// applies flush to zero if the guest turned it on
    #[inline(always)]
    fn flush(&self, value: f32) -> f32 {
        if self.fpscr & FPSCR_FZ != 0 && value != 0.0 && value.is_subnormal() {
            if value.is_sign_negative() {
                -0.0
            } else {
                0.0
            }
        } else {
            value
        }
    }

    #[inline(always)]
    fn flush_f64(&self, value: f64) -> f64 {
        if self.fpscr & FPSCR_FZ != 0 && value != 0.0 && value.is_subnormal() {
            if value.is_sign_negative() {
                -0.0
            } else {
                0.0
            }
        } else {
            value
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.fpexc & (1 << 30) != 0
    }
}
