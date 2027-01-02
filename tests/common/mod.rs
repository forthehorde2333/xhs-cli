//! 集成测试共享辅助：固定种子 XorShift64（手写，零依赖，可复现属性测试输入）。
//! 注意：本文件位于子目录，不会被 cargo 当成独立 test binary。

#![allow(dead_code)]

/// 标准 64 位移位异或三式 XorShift。
pub struct XorShift(pub u64);

impl XorShift {
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// 取 `[0, n)` 的 u64 随机数（n 必须 > 0）。
    pub fn range(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// 同 `range`，额外断言 n >= 1。
    pub fn below(&mut self, n: u64) -> u64 {
        assert!(n > 0, "below(n) 要求 n >= 1");
        self.next() % n
    }

    /// `[0, n)` 的 usize 随机数（n 必须 > 0）。
    pub fn below_usize(&mut self, n: usize) -> usize {
        assert!(n > 0, "below_usize(n) 要求 n >= 1");
        (self.next() % n as u64) as usize
    }
}
