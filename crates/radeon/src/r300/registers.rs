//! Addresses of the registers that this crate knows (R3xx guide, chapter 1)

/// The registers of the 3D part, which [`R300`](super::R300) keeps
pub const FIRST: u32 = 0x2000;
pub const END: u32 = 0x5000;

pub use crate::card::{CP_IB_BASE, CP_IB_BUFSZ, CP_IB2_BASE, CP_IB2_BUFSZ};

/// Second addresses of the viewport registers
pub const VAP_VPORT_ALIAS: u32 = 0x1d98;

pub const VAP_PORT_DATA: u32 = 0x2000;
pub const VAP_PORT_IDX: u32 = 0x2040;
pub const VAP_CNTL: u32 = 0x2080;
pub const VAP_VF_CNTL: u32 = 0x2084;
pub const VAP_OUT_VTX_FMT_0: u32 = 0x2090;
pub const VAP_OUT_VTX_FMT_1: u32 = 0x2094;
pub const VAP_VPORT_XSCALE: u32 = 0x2098;
pub const VAP_VTE_CNTL: u32 = 0x20b0;
pub const VAP_VTX_SIZE: u32 = 0x20b4;
pub const VAP_PORT_DATA_IDX_128: u32 = 0x20b8;
pub const VAP_VTX_NUM_ARRAYS: u32 = 0x20c0;
pub const VAP_VTX_AOS_ATTR: u32 = 0x20c4;
pub const VAP_VF_MAX_VTX_INDX: u32 = 0x2134;
pub const VAP_VF_MIN_VTX_INDX: u32 = 0x2138;
pub const VAP_CNTL_STATUS: u32 = 0x2140;
pub const VAP_PROG_STREAM_CNTL: u32 = 0x2150;
/// `VAP_VSM_VTX_ASSM` in Mesa
pub const VAP_VTX_ASSEMBLY: u32 = 0x2184;
pub const VAP_PSC_SGN_NORM_CNTL: u32 = 0x21dc;
pub const VAP_PROG_STREAM_CNTL_EXT: u32 = 0x21e0;
pub const VAP_PVS_VECTOR_INDX: u32 = 0x2200;
pub const VAP_PVS_VECTOR_DATA: u32 = 0x2204;
pub const VAP_PVS_VECTOR_DATA_128: u32 = 0x2208;
pub const VAP_CLIP_CNTL: u32 = 0x221c;
pub const VAP_PVS_FLOW_CNTL_ADDRS: u32 = 0x2230;
pub const VAP_PVS_FLOW_CNTL_LOOP_INDEX: u32 = 0x2290;
pub const VAP_PVS_CODE_CNTL_0: u32 = 0x22d0;
pub const VAP_PVS_CONST_CNTL: u32 = 0x22d4;
pub const VAP_PVS_FLOW_CNTL_OPC: u32 = 0x22dc;
pub const VAP_VTX_ST_POS_0_X_4: u32 = 0x2300;
pub const VAP_VTX_ST_NORM_0_X: u32 = 0x2310;
pub const VAP_VTX_ST_CLR_0_R: u32 = 0x2320;
pub const VAP_VTX_ST_TEX_0_S: u32 = 0x23a0;
pub const VAP_VTX_ST_EDGE_FLAGS: u32 = 0x245c;
pub const VAP_VTX_ST_CLR_0_PKD: u32 = 0x2470;
pub const VAP_VTX_ST_POS_0_X_2: u32 = 0x2490;
pub const VAP_VTX_ST_NORM_0_PKD: u32 = 0x2498;
pub const VAP_VTX_ST_POS_0_X_3: u32 = 0x24a0;
pub const VAP_VTX_ST_END_OF_PKT: u32 = 0x24ac;

pub const GB_ENABLE: u32 = 0x4008;
pub const GB_TILE_CONFIG: u32 = 0x4018;
pub const GB_SELECT: u32 = 0x401c;
pub const GB_AA_CONFIG: u32 = 0x4020;
pub const GB_Z_PEQ_CONFIG: u32 = 0x4028;

pub const TX_INVALTAGS: u32 = 0x4100;
pub const TX_ENABLE: u32 = 0x4104;

pub const GA_POINT_S0: u32 = 0x4200;
pub const GA_TRIANGLE_STIPPLE: u32 = 0x4214;
pub const GA_POINT_SIZE: u32 = 0x421c;
pub const GA_POINT_MINMAX: u32 = 0x4230;
pub const GA_LINE_CNTL: u32 = 0x4234;
pub const GA_FOG_SCALE: u32 = 0x4294;
pub const GA_LINE_STIPPLE_CONFIG: u32 = 0x4238;
pub const GA_LINE_S0: u32 = 0x4264;
pub const GA_COLOR_CONTROL: u32 = 0x4278;
pub const GA_POLY_MODE: u32 = 0x4288;
pub const GA_ROUND_MODE: u32 = 0x428c;
pub const GA_OFFSET: u32 = 0x4290;

pub const SU_TEX_WRAP: u32 = 0x42a0;
pub const SU_POLY_OFFSET_FRONT_SCALE: u32 = 0x42a4;
pub const SU_POLY_OFFSET_ENABLE: u32 = 0x42b4;
pub const SU_CULL_MODE: u32 = 0x42b8;
pub const SU_DEPTH_SCALE: u32 = 0x42c0;
pub const SU_DEPTH_OFFSET: u32 = 0x42c4;
pub const SU_REG_DEST: u32 = 0x42c8;

pub const RS_COUNT: u32 = 0x4300;
pub const RS_INST_COUNT: u32 = 0x4304;
pub const RS_IP: u32 = 0x4310;
pub const RS_INST: u32 = 0x4330;

pub const SC_CLIP_0_A: u32 = 0x43b0;
pub const SC_CLIP_RULE: u32 = 0x43d0;
pub const SC_SCISSOR0: u32 = 0x43e0;
pub const SC_SCISSOR1: u32 = 0x43e4;
pub const SC_SCREENDOOR: u32 = 0x43e8;

pub const TX_FILTER0: u32 = 0x4400;
pub const TX_FILTER1: u32 = 0x4440;
pub const TX_FORMAT0: u32 = 0x4480;
pub const TX_FORMAT1: u32 = 0x44c0;
pub const TX_FORMAT2: u32 = 0x4500;
pub const TX_OFFSET: u32 = 0x4540;
pub const TX_CHROMA_KEY: u32 = 0x4580;
pub const TX_BORDER_COLOR: u32 = 0x45c0;

pub const US_CONFIG: u32 = 0x4600;
pub const US_CODE_OFFSET: u32 = 0x4608;
pub const US_CODE_ADDR: u32 = 0x4610;
pub const US_TEX_INST: u32 = 0x4620;
pub const US_OUT_FMT: u32 = 0x46a4;
pub const US_ALU_RGB_ADDR: u32 = 0x46c0;
pub const US_ALU_ALPHA_ADDR: u32 = 0x47c0;
pub const US_ALU_RGB_INST: u32 = 0x48c0;
pub const US_ALU_ALPHA_INST: u32 = 0x49c0;
pub const US_ALU_INST_END: u32 = 0x4ac0;

pub const FG_FOG_BLEND: u32 = 0x4bc0;
pub const FG_FOG_FACTOR: u32 = 0x4bc4;
pub const FG_FOG_COLOR_R: u32 = 0x4bc8;
pub const FG_ALPHA_FUNC: u32 = 0x4bd4;
pub const FG_DEPTH_SRC: u32 = 0x4bd8;
pub const US_ALU_CONST: u32 = 0x4c00;

pub const RB3D_CCTL: u32 = 0x4e00;
pub const RB3D_COLOR_CLEAR_VALUE: u32 = 0x4e14;
pub const RB3D_BLENDCNTL: u32 = 0x4e04;
pub const RB3D_ABLENDCNTL: u32 = 0x4e08;
pub const RB3D_COLOR_CHANNEL_MASK: u32 = 0x4e0c;
pub const RB3D_CONSTANT_COLOR: u32 = 0x4e10;
pub const RB3D_ROPCNTL: u32 = 0x4e18;
pub const RB3D_COLOROFFSET: u32 = 0x4e28;
pub const RB3D_COLORPITCH: u32 = 0x4e38;
pub const RB3D_DSTCACHE_CTLSTAT: u32 = 0x4e4c;
pub const RB3D_CMASK_OFFSET: u32 = 0x4e54;
pub const RB3D_CMASK_PITCH: u32 = 0x4e64;
pub const RB3D_AARESOLVE_OFFSET: u32 = 0x4e80;
pub const RB3D_AARESOLVE_PITCH: u32 = 0x4e84;
pub const RB3D_AARESOLVE_CTL: u32 = 0x4e88;

pub const ZB_CNTL: u32 = 0x4f00;
pub const ZB_ZSTENCILCNTL: u32 = 0x4f04;
pub const ZB_STENCILREFMASK: u32 = 0x4f08;
pub const ZB_FORMAT: u32 = 0x4f10;
pub const ZB_ZCACHE_CTLSTAT: u32 = 0x4f18;
pub const ZB_BW_CNTL: u32 = 0x4f1c;
pub const ZB_DEPTHOFFSET: u32 = 0x4f20;
pub const ZB_DEPTHPITCH: u32 = 0x4f24;
pub const ZB_DEPTHCLEARVALUE: u32 = 0x4f28;
pub const ZB_ZMASK_OFFSET: u32 = 0x4f30;
pub const ZB_ZMASK_PITCH: u32 = 0x4f34;
pub const ZB_ZPASS_DATA: u32 = 0x4f58;
pub const ZB_ZPASS_ADDR: u32 = 0x4f5c;
