pub const SHM_NAME: &str = r"Local\ASIOBlueBridge";
pub const DATA_EVENT_NAME: &str = r"Local\ASIOBlueEvent";
pub const CONFIG_EVENT_NAME: &str = r"Local\ASIOBlueConfigChanged";
pub const DRIVER_MUTEX_NAME: &str = r"Local\ASIOBlueDriverMutex";
pub const INSTANCE_LOCK_FILE: &str = "ASIOBlue.lock";

pub const MAGIC: u64 = 0x4243_4153_494F_0002;
pub const HEADER_SIZE: usize = 512;
pub const CHANNELS: u32 = 2;
pub const FORMAT_I16: u64 = 1;
pub const FORMAT_I32: u64 = 2;
pub const FORMAT_F32: u64 = 3;
pub const BPF: usize = (CHANNELS as usize) * 4;

// Exact 129 pages * 4096 bytes = 528896 bytes -> 512 header + 65984 stereo I32 frames
pub const DEFAULT_RING_FRAMES: usize = 65_984;
pub const TOTAL_MAPPING_BYTES: usize = HEADER_SIZE + DEFAULT_RING_FRAMES * BPF;

// Header words (64-bit atomics in first 512 bytes):
pub const W_MAGIC: usize = 0;
pub const W_RATE: usize = 1;
pub const W_CHANNELS: usize = 2;
pub const W_FORMAT: usize = 3;
pub const W_GENERATION: usize = 4;
pub const W_WRITE_POS: usize = 5;
pub const W_READ_POS: usize = 6;
pub const W_DEVICE_RATE: usize = 7;
pub const W_DEVICE_BITS: usize = 8;
pub const W_CORE_READY: usize = 9;
pub const W_QUEUE_DEPTH: usize = 10;
pub const W_TARGET_SAFETY_MS: usize = 11;

pub const SETUP_EXE_NAME: &str = "asioblue-setup.exe";
pub mod settings;
