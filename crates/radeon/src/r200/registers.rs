//! Addresses of the registers that this crate knows. Names and meanings are those of
//! Mesa's r200_reg.h (see `THIRD-PARTY.md`).

/// The registers of the 3D part, from the first to the last one of each group
pub(super) const GROUPS: [(u32, u32); 4] = [
    (FIRST, 0x1dbc),
    (0x2080, 0x26f0),
    (0x2c00, 0x2ffc),
    (0x3200, LAST),
];
pub(super) const FIRST: u32 = 0x1c14;
pub(super) const LAST: u32 = 0x32fc;

pub const PP_MISC: u32 = 0x1c14;
/// The color, and where the part of the fog comes from
pub const PP_FOG_COLOR: u32 = 0x1c18;
pub const RB3D_DEPTHOFFSET: u32 = 0x1c24;
pub const RB3D_DEPTHPITCH: u32 = 0x1c28;
pub const RB3D_ZSTENCILCNTL: u32 = 0x1c2c;
/// Not in that file, and the name is ours. That `CLEAR_ZMASK` clears to this value is
/// taken from what ATI's OpenGL for Mac OS 9 writes before it: all bits for Quake 3,
/// and 0x007f_ffff for Unreal Tournament, which turns the direction of depths around
/// in every second picture. Guess: it starts with all bits set.
pub const RB3D_DEPTHCLEARVALUE: u32 = 0x1c30;
/// Not in that file either. ATI's OpenGL for Mac OS X 10.4 divides the memory of the mask
/// between its windows. It writes here where the part of a depth buffer begins, and the
/// same number into `CLEAR_ZMASK`; the next part begins 16 further for each word.
pub const RB3D_DEPTHMASKOFFSET: u32 = 0x1c34;
pub const PP_CNTL: u32 = 0x1c38;
pub const RB3D_CNTL: u32 = 0x1c3c;
pub const RB3D_COLOROFFSET: u32 = 0x1c40;
pub const RE_WIDTH_HEIGHT: u32 = 0x1c44;
pub const RB3D_COLORPITCH: u32 = 0x1c48;
pub const SE_CNTL: u32 = 0x1c4c;
pub const RE_CNTL: u32 = 0x1c50;
pub const RE_SCISSOR_TL_0: u32 = 0x1cd8;
pub const RE_SCISSOR_BR_0: u32 = 0x1cdc;
pub const RB3D_STENCILREFMASK: u32 = 0x1d7c;
pub const RB3D_ROPCNTL: u32 = 0x1d80;
pub const RB3D_PLANEMASK: u32 = 0x1d84;
/// Scale and offset of X, then Y, then Z
pub const SE_VPORT_XSCALE: u32 = 0x1d98;
pub const SE_ZBIAS_FACTOR: u32 = 0x1db0;
pub const SE_ZBIAS_CONSTANT: u32 = 0x1db4;
/// In 16ths of a pixel
pub const SE_LINE_WIDTH: u32 = 0x1db8;
pub const SE_VAP_CNTL: u32 = 0x2080;
pub const SE_VTX_FMT_0: u32 = 0x2088;
pub const SE_VTX_FMT_1: u32 = 0x208c;
pub const SE_VTE_CNTL: u32 = 0x20b0;
/// How many arrays with vertices there are
pub const SE_VTX_NUM_ARRAYS: u32 = 0x20c0;
/// The sizes of two arrays, then the addresses of both. More pairs follow.
pub const SE_VTX_AOS_ATTR01: u32 = 0x20c4;
pub const SE_VAP_CNTL_STATUS: u32 = 0x2140;
pub const SE_TCL_VECTOR_INDX: u32 = 0x2200;
pub const SE_TCL_VECTOR_DATA: u32 = 0x2204;
pub const SE_TCL_SCALAR_INDX: u32 = 0x2208;
pub const SE_TCL_SCALAR_DATA: u32 = 0x220c;
/// Matrices from model to eye coordinates, where the viewer is at 0
pub const SE_TCL_MATRIX_SEL_0: u32 = 0x2230;
/// The same for normals
pub const SE_TCL_MATRIX_SEL_1: u32 = 0x2234;
/// Matrices from model to clip coordinates
pub const SE_TCL_MATRIX_SEL_2: u32 = 0x2238;
/// Matrices for texture coordinates
pub const SE_TCL_MATRIX_SEL_3: u32 = 0x223c;
pub const SE_TCL_MATRIX_SEL_4: u32 = 0x2240;
pub const SE_TCL_OUTPUT_VTX_COMP_SEL: u32 = 0x2250;
pub const SE_TCL_LIGHT_MODEL_CTL_0: u32 = 0x2268;
/// Where the colors of the material come from, four bits for each
pub const SE_TCL_LIGHT_MODEL_CTL_1: u32 = 0x226c;
/// Two lights in each of four registers
pub const SE_TCL_PER_LIGHT_CTL_0: u32 = 0x2270;
/// Which texture coordinates are calculated, and which are multiplied by a matrix
pub const SE_TCL_TEX_PROC_CTL_0: u32 = 0x22b0;
/// What they are calculated from, four bits for each
pub const SE_TCL_TEX_PROC_CTL_1: u32 = 0x22b4;
pub const SE_TCL_UCP_VERT_BLEND_CTL: u32 = 0x22c0;
/// The first and the last instruction
pub const SE_VAP_PROGRAM_CNTL_0: u32 = 0x22d0;
/// The first and the last constant
pub const SE_VAP_PROGRAM_CNTL_1: u32 = 0x22d4;
/// In 16ths of a pixel, then the largest one that a program may have
pub const RE_POINTSIZE: u32 = 0x2648;
pub const RE_TOP_LEFT: u32 = 0x26c0;
pub const RE_AUX_SCISSOR_CNTL: u32 = 0x26f0;
/// Unit n has these registers [`TEXTURE_STEP`] bytes further.
pub const PP_TXFILTER: u32 = 0x2c00;
pub const PP_TXFORMAT: u32 = 0x2c04;
pub const PP_TXFORMAT_X: u32 = 0x2c08;
pub const PP_TXSIZE: u32 = 0x2c0c;
pub const PP_TXPITCH: u32 = 0x2c10;
pub const PP_BORDER_COLOR: u32 = 0x2c14;
pub const PP_CUBIC_FACES: u32 = 0x2c18;
pub const TEXTURE_STEP: u32 = 0x20;
pub const PP_CNTL_X: u32 = 0x2cc4;
/// Unit n has this register [`OFFSET_STEP`] bytes further.
pub const PP_TXOFFSET: u32 = 0x2d00;
pub const OFFSET_STEP: u32 = 0x18;
/// Eight constants
pub const PP_TFACTOR: u32 = 0x2ee0;
/// Four registers for each stage: how to combine the color, more about it, and the
/// same for alpha
pub const PP_TXCBLEND: u32 = 0x2f00;
pub const RB3D_BLENDCOLOR: u32 = 0x3218;
pub const RB3D_ABLENDCNTL: u32 = 0x321c;
pub const RB3D_CBLENDCNTL: u32 = 0x3220;
/// Drivers write zero before they draw what they want to count.
pub const RB3D_ZPASS_DATA: u32 = 0x3290;
/// Where the card then writes how many pixels passed the depth test
pub const RB3D_ZPASS_ADDR: u32 = 0x3294;

/// The first three texture units also have the addresses that they had in the
/// R100. ATI's driver for Mac OS X 10.2 uses those, and the new ones only for
/// what is new, or for the other three units.
pub(super) fn without_alias(address: u32) -> u32 {
    let unit = |first: u32, step| (address - first) / step * TEXTURE_STEP;
    match address {
        // Guess: there is one register for colors, also under its old address.
        0x1c20 => RB3D_CBLENDCNTL,
        0x1c54..0x1c9c => {
            let unit = (address - 0x1c54) / 0x18;
            match (address - 0x1c54) % 0x18 {
                0 => PP_TXFILTER + unit * TEXTURE_STEP,
                4 => PP_TXFORMAT + unit * TEXTURE_STEP,
                8 => PP_TXOFFSET + unit * OFFSET_STEP,
                0x14 => PP_TFACTOR + unit * 4,
                // How the R100 combines colors
                _ => address,
            }
        }
        0x1d04..0x1d1c if address & 4 != 0 => PP_TXSIZE + unit(0x1d04, 8),
        0x1d04..0x1d1c => PP_TXPITCH + unit(0x1d08, 8),
        0x1d24..0x1d30 => PP_CUBIC_FACES + unit(0x1d24, 4),
        0x1d40..0x1d4c => PP_BORDER_COLOR + unit(0x1d40, 4),
        _ => address,
    }
}
