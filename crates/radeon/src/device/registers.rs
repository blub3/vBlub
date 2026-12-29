//! The registers outside the 3D part that this crate knows. Numbers and fields:
//! register header of the X driver (`radeon_reg.h`) and of its DRM module, both
//! under the MIT license, unless a comment names another source.

/// A register that can be written and read back, whatever else it does
#[derive(Debug)]
pub(super) struct Register {
    pub address: u32,
    pub name: &'static str,
    /// Value after a reset
    pub reset: u32,
    /// Bits that the guest can change
    pub writable: u32,
}

macro_rules! registers {
    ($($name:ident = $address:literal $(reset $reset:literal)? $(writable $writable:literal)?;)*) => {
        $(pub const $name: u32 = $address;)*

        /// By address
        pub(super) const ALL: &[Register] = &[$(Register {
            address: $address,
            name: stringify!($name),
            reset: 0 $(| $reset)?,
            writable: registers!(@mask $($writable)?),
        }),*];
    };
    (@mask) => { u32::MAX };
    (@mask $mask:literal) => { $mask };
}

// Resets are zero where nothing public tells the value. `writable 0` stands for
// registers whose bits are all made up when they are read, or do something when
// they are written.
registers! {
    MM_INDEX = 0x0000 writable 0xffff_fffc;
    MM_DATA = 0x0004 writable 0;
    CLOCK_CNTL_INDEX = 0x0008 writable 0x0000_03bf;
    CLOCK_CNTL_DATA = 0x000c writable 0;
    BIOS_0_SCRATCH = 0x0010;
    BIOS_1_SCRATCH = 0x0014;
    BIOS_2_SCRATCH = 0x0018;
    BIOS_3_SCRATCH = 0x001c;
    BIOS_4_SCRATCH = 0x0020;
    BIOS_5_SCRATCH = 0x0024;
    BIOS_6_SCRATCH = 0x0028;
    BIOS_7_SCRATCH = 0x002c;
    BUS_CNTL = 0x0030;
    BUS_CNTL1 = 0x0034;
    GEN_INT_CNTL = 0x0040;
    GEN_INT_STATUS = 0x0044 writable 0;
    CRTC_GEN_CNTL = 0x0050;
    CRTC_EXT_CNTL = 0x0054;
    DAC_CNTL = 0x0058 writable 0xffff_ff7f;
    CRTC_STATUS = 0x005c writable 0;
    // Lines for DDC. The inputs are not writable.
    GPIO_VGA_DDC = 0x0060 writable 0xffff_00ff;
    GPIO_DVI_DDC = 0x0064 writable 0xffff_00ff;
    GPIO_MONID = 0x0068 writable 0xffff_00ff;
    GPIO_CRT2_DDC = 0x006c writable 0xffff_00ff;
    DAC_CNTL2 = 0x007c writable 0xffff_f0ff;
    I2C_CNTL_0 = 0x0090;
    I2C_CNTL_1 = 0x0094;
    I2C_DATA = 0x0098;
    PALETTE_INDEX = 0x00b0 writable 0x00ff_00ff;
    PALETTE_DATA = 0x00b4 writable 0;
    PALETTE_30_DATA = 0x00b8 writable 0;
    // M56 register reference, 2.2: aperture byte order and VGA switches
    CONFIG_CNTL = 0x00e0 writable 0x0000_0330;
    RBBM_SOFT_RESET = 0x00f0;
    CONFIG_MEMSIZE = 0x00f8 writable 0xfff0_0000;
    CONFIG_APER_0_BASE = 0x0100 writable 0;
    CONFIG_APER_1_BASE = 0x0104 writable 0;
    CONFIG_APER_SIZE = 0x0108 writable 0;
    CONFIG_REG_1_BASE = 0x010c writable 0;
    CONFIG_REG_APER_SIZE = 0x0110 writable 0;
    HOST_PATH_CNTL = 0x0130;
    HDP_DEBUG = 0x0138;
    SW_SEMAPHORE = 0x013c;
    MEM_CNTL = 0x0140;
    MEM_TIMING_CNTL = 0x0144;
    MC_FB_LOCATION = 0x0148;
    // No AGP: the start is behind the end.
    MC_AGP_LOCATION = 0x014c reset 0x0000_ffff;
    MC_STATUS = 0x0150 writable 0;
    MEM_INIT_LAT_TIMER = 0x0154;
    MEM_SDRAM_MODE_REG = 0x0158;
    AGP_BASE = 0x0170;
    AGP_CNTL = 0x0174;
    MC_READ_CNTL_AB = 0x017c;
    // Translation of addresses, "PCI GART"
    AIC_CNTL = 0x01d0;
    AIC_STAT = 0x01d4;
    AIC_PT_BASE = 0x01d8;
    AIC_LO_ADDR = 0x01dc;
    AIC_HI_ADDR = 0x01e0;
    AIC_TLB_ADDR = 0x01e4;
    AIC_TLB_DATA = 0x01e8;
    MC_IND_INDEX = 0x01f8 writable 0x0000_013f;
    MC_IND_DATA = 0x01fc writable 0;
    // The first head
    CRTC_H_TOTAL_DISP = 0x0200;
    CRTC_H_SYNC_STRT_WID = 0x0204;
    CRTC_V_TOTAL_DISP = 0x0208;
    CRTC_V_SYNC_STRT_WID = 0x020c;
    CRTC_VLINE_CRNT_VLINE = 0x0210 writable 0x0000_07ff;
    CRTC_CRNT_FRAME = 0x0214 writable 0;
    CRTC_GUI_TRIG_VLINE = 0x0218;
    CRTC_OFFSET_RIGHT = 0x0220;
    CRTC_OFFSET = 0x0224 writable 0xbfff_ffff;
    CRTC_OFFSET_CNTL = 0x0228;
    CRTC_PITCH = 0x022c;
    OVR_CLR = 0x0230;
    OVR_WID_LEFT_RIGHT = 0x0234;
    OVR_WID_TOP_BOTTOM = 0x0238;
    DISPLAY_BASE_ADDR = 0x023c;
    FP_CRTC_H_TOTAL_DISP = 0x0250;
    FP_CRTC_V_TOTAL_DISP = 0x0254;
    CUR_OFFSET = 0x0260;
    CUR_HORZ_VERT_POSN = 0x0264;
    CUR_HORZ_VERT_OFF = 0x0268;
    CUR_CLR0 = 0x026c;
    CUR_CLR1 = 0x0270;
    FP_HORZ_VERT_ACTIVE = 0x0278;
    CRTC_MORE_CNTL = 0x027c;
    DAC_EXT_CNTL = 0x0280;
    FP_GEN_CNTL = 0x0284;
    FP2_GEN_CNTL = 0x0288;
    FP_HORZ_STRETCH = 0x028c;
    FP_VERT_STRETCH = 0x0290;
    TMDS_TRANSMITTER_CNTL = 0x02a4;
    TMDS_PLL_CNTL = 0x02a8;
    FP_H_SYNC_STRT_WID = 0x02c4;
    FP_V_SYNC_STRT_WID = 0x02c8;
    LVDS_GEN_CNTL = 0x02d0;
    LVDS_PLL_CNTL = 0x02d4;
    DVI_I2C_CNTL_0 = 0x02e0;
    DVI_I2C_CNTL_1 = 0x02e4;
    DVI_I2C_DATA = 0x02e8;
    GRPH_BUFFER_CNTL = 0x02f0;
    // The second head
    CRTC2_H_TOTAL_DISP = 0x0300;
    CRTC2_H_SYNC_STRT_WID = 0x0304;
    CRTC2_V_TOTAL_DISP = 0x0308;
    CRTC2_V_SYNC_STRT_WID = 0x030c;
    CRTC2_VLINE_CRNT_VLINE = 0x0310 writable 0x0000_07ff;
    CRTC2_CRNT_FRAME = 0x0314 writable 0;
    CRTC2_GUI_TRIG_VLINE = 0x0318;
    CRTC2_OFFSET = 0x0324 writable 0xbfff_ffff;
    CRTC2_OFFSET_CNTL = 0x0328;
    CRTC2_PITCH = 0x032c;
    DISPLAY2_BASE_ADDR = 0x033c;
    CRTC_TILE_X0_Y0 = 0x0350;
    CRTC2_TILE_X0_Y0 = 0x0358;
    CUR2_OFFSET = 0x0360;
    CUR2_HORZ_VERT_POSN = 0x0364;
    CUR2_HORZ_VERT_OFF = 0x0368;
    CUR2_CLR0 = 0x036c;
    CUR2_CLR1 = 0x0370;
    FP_H2_SYNC_STRT_WID = 0x03c4;
    FP_V2_SYNC_STRT_WID = 0x03c8;
    GRPH2_BUFFER_CNTL = 0x03f0;
    CRTC2_GEN_CNTL = 0x03f8;
    CRTC2_STATUS = 0x03fc writable 0;
    // The overlay for video, which is not shown
    OV0_SCALE_CNTL = 0x0420;
    // Command processor: R5xx guide, 11.1
    CP_RB_BASE = 0x0700 writable 0xffff_fffc;
    CP_RB_CNTL = 0x0704;
    CP_RB_RPTR_ADDR = 0x070c;
    CP_RB_RPTR = 0x0710 writable 0;
    CP_RB_WPTR = 0x0714 writable 0x007f_ffff;
    CP_RB_WPTR_DELAY = 0x0718;
    CP_RB_RPTR_WR = 0x071c writable 0x007f_ffff;
    CP_GUI_SRC_ADDR = 0x0720;
    CP_GUI_DST_ADDR = 0x0724;
    CP_GUI_COMMAND = 0x0728;
    CP_CSQ_CNTL = 0x0740 writable 0xf000_0000;
    CP_CSQ_MODE = 0x0744;
    CP_SCRATCH_UMSK = 0x0770;
    CP_SCRATCH_ADDR = 0x0774;
    CP_CSQ_AVAIL = 0x07b8 writable 0;
    CP_STAT = 0x07c0 writable 0;
    CP_VID_SRC_ADDR = 0x07c4;
    CP_VID_DST_ADDR = 0x07c8;
    CP_VID_COMMAND = 0x07cc;
    CP_ME_CNTL = 0x07d0 reset 0x4000_0000 writable 0x401f_0000;
    CP_ME_RAM_ADDR = 0x07d4 writable 0x0000_00ff;
    CP_ME_RAM_RADDR = 0x07d8 writable 0;
    CP_ME_RAM_DATAH = 0x07dc writable 0x0000_00ff;
    CP_ME_RAM_DATAL = 0x07e0 writable 0;
    CP_CSQ_STAT = 0x07f8 writable 0;
    CP_CSQ2_STAT = 0x07fc writable 0;
    // Guess: the table of `AIC_CNTL` on the R300. No document names it. ATI's
    // driver for Mac OS X writes the address of a page here, and nothing to
    // `AIC_PT_BASE`, right before it switches the translation on.
    AIC_PT_BASE_R300 = 0x0ab0;
    SURFACE_CNTL = 0x0b00;
    SURFACE0_LOWER_BOUND = 0x0b04;
    SURFACE0_UPPER_BOUND = 0x0b08;
    SURFACE0_INFO = 0x0b0c;
    SURFACE1_LOWER_BOUND = 0x0b14;
    SURFACE1_UPPER_BOUND = 0x0b18;
    SURFACE1_INFO = 0x0b1c;
    SURFACE2_LOWER_BOUND = 0x0b24;
    SURFACE2_UPPER_BOUND = 0x0b28;
    SURFACE2_INFO = 0x0b2c;
    SURFACE3_LOWER_BOUND = 0x0b34;
    SURFACE3_UPPER_BOUND = 0x0b38;
    SURFACE3_INFO = 0x0b3c;
    SURFACE4_LOWER_BOUND = 0x0b44;
    SURFACE4_UPPER_BOUND = 0x0b48;
    SURFACE4_INFO = 0x0b4c;
    SURFACE5_LOWER_BOUND = 0x0b54;
    SURFACE5_UPPER_BOUND = 0x0b58;
    SURFACE5_INFO = 0x0b5c;
    SURFACE6_LOWER_BOUND = 0x0b64;
    SURFACE6_UPPER_BOUND = 0x0b68;
    SURFACE6_INFO = 0x0b6c;
    SURFACE7_LOWER_BOUND = 0x0b74;
    SURFACE7_UPPER_BOUND = 0x0b78;
    SURFACE7_INFO = 0x0b7c;
    DISP_MISC_CNTL = 0x0d00;
    DAC_MACRO_CNTL = 0x0d04;
    DISP_PWR_MAN = 0x0d08;
    DISP_HW_DEBUG = 0x0d14;
    DISP_MERGE_CNTL = 0x0d60;
    DISP_OUTPUT_CNTL = 0x0d64;
    DISP2_MERGE_CNTL = 0x0d68;
    RBBM_STATUS = 0x0e40 writable 0;
    // The device's PCI configuration, to be read here too
    PCI_ID = 0x0f00 writable 0;
    PCI_CLASS = 0x0f08 writable 0;
    PCI_MEMORY_BASE = 0x0f10 writable 0;
    PCI_REGISTER_BASE = 0x0f18 writable 0;
    AGP_STATUS = 0x0f5c writable 0;
    AGP_COMMAND = 0x0f60;
    // 2D engine
    DST_OFFSET = 0x1404;
    DST_PITCH = 0x1408;
    DST_WIDTH = 0x140c writable 0x0000_3fff;
    DST_HEIGHT = 0x1410 writable 0x0000_3fff;
    SRC_X = 0x1414 writable 0x0000_3fff;
    SRC_Y = 0x1418 writable 0x0000_3fff;
    DST_X = 0x141c writable 0x0000_3fff;
    DST_Y = 0x1420 writable 0x0000_3fff;
    SRC_PITCH_OFFSET = 0x1428;
    DST_PITCH_OFFSET = 0x142c;
    SRC_Y_X = 0x1434;
    DST_Y_X = 0x1438;
    DST_HEIGHT_WIDTH = 0x143c;
    DP_GUI_MASTER_CNTL = 0x146c;
    BRUSH_SCALE = 0x1470;
    BRUSH_Y_X = 0x1474;
    DP_BRUSH_BKGD_CLR = 0x1478;
    DP_BRUSH_FRGD_CLR = 0x147c;
    BRUSH_DATA0 = 0x1480;
    BRUSH_DATA1 = 0x1484;
    BRUSH_DATA2 = 0x1488;
    BRUSH_DATA3 = 0x148c;
    BRUSH_DATA4 = 0x1490;
    BRUSH_DATA5 = 0x1494;
    BRUSH_DATA6 = 0x1498;
    BRUSH_DATA7 = 0x149c;
    BRUSH_DATA8 = 0x14a0;
    BRUSH_DATA9 = 0x14a4;
    BRUSH_DATA10 = 0x14a8;
    BRUSH_DATA11 = 0x14ac;
    BRUSH_DATA12 = 0x14b0;
    BRUSH_DATA13 = 0x14b4;
    BRUSH_DATA14 = 0x14b8;
    BRUSH_DATA15 = 0x14bc;
    BRUSH_DATA16 = 0x14c0;
    BRUSH_DATA17 = 0x14c4;
    BRUSH_DATA18 = 0x14c8;
    BRUSH_DATA19 = 0x14cc;
    BRUSH_DATA20 = 0x14d0;
    BRUSH_DATA21 = 0x14d4;
    BRUSH_DATA22 = 0x14d8;
    BRUSH_DATA23 = 0x14dc;
    BRUSH_DATA24 = 0x14e0;
    BRUSH_DATA25 = 0x14e4;
    BRUSH_DATA26 = 0x14e8;
    BRUSH_DATA27 = 0x14ec;
    BRUSH_DATA28 = 0x14f0;
    BRUSH_DATA29 = 0x14f4;
    BRUSH_DATA30 = 0x14f8;
    BRUSH_DATA31 = 0x14fc;
    BRUSH_DATA32 = 0x1500;
    BRUSH_DATA33 = 0x1504;
    BRUSH_DATA34 = 0x1508;
    BRUSH_DATA35 = 0x150c;
    BRUSH_DATA36 = 0x1510;
    BRUSH_DATA37 = 0x1514;
    BRUSH_DATA38 = 0x1518;
    BRUSH_DATA39 = 0x151c;
    BRUSH_DATA40 = 0x1520;
    BRUSH_DATA41 = 0x1524;
    BRUSH_DATA42 = 0x1528;
    BRUSH_DATA43 = 0x152c;
    BRUSH_DATA44 = 0x1530;
    BRUSH_DATA45 = 0x1534;
    BRUSH_DATA46 = 0x1538;
    BRUSH_DATA47 = 0x153c;
    BRUSH_DATA48 = 0x1540;
    BRUSH_DATA49 = 0x1544;
    BRUSH_DATA50 = 0x1548;
    BRUSH_DATA51 = 0x154c;
    BRUSH_DATA52 = 0x1550;
    BRUSH_DATA53 = 0x1554;
    BRUSH_DATA54 = 0x1558;
    BRUSH_DATA55 = 0x155c;
    BRUSH_DATA56 = 0x1560;
    BRUSH_DATA57 = 0x1564;
    BRUSH_DATA58 = 0x1568;
    BRUSH_DATA59 = 0x156c;
    BRUSH_DATA60 = 0x1570;
    BRUSH_DATA61 = 0x1574;
    BRUSH_DATA62 = 0x1578;
    BRUSH_DATA63 = 0x157c;
    DST_WIDTH_X = 0x1588;
    DST_HEIGHT_WIDTH_8 = 0x158c;
    SRC_X_Y = 0x1590;
    DST_X_Y = 0x1594;
    DST_WIDTH_HEIGHT = 0x1598;
    DST_WIDTH_X_INCY = 0x159c;
    DST_HEIGHT_Y = 0x15a0;
    SRC_OFFSET = 0x15ac;
    SRC_PITCH = 0x15b0;
    DST_HEIGHT_WIDTH_BW = 0x15b4;
    CLR_CMP_CNTL = 0x15c0;
    CLR_CMP_CLR_SRC = 0x15c4;
    CLR_CMP_CLR_DST = 0x15c8;
    CLR_CMP_MASK = 0x15cc reset 0xffff_ffff;
    // Guesses, from what ATI's driver for Mac OS X writes for each copy. How to
    // swap what is outside the card's memory: 2 for 32 bits, 0 for bytes.
    DST_SWAP = 0x15d0;
    SRC_SWAP = 0x15d4;
    DP_SRC_FRGD_CLR = 0x15d8;
    DP_SRC_BKGD_CLR = 0x15dc;
    SCRATCH_REG0 = 0x15e0;
    SCRATCH_REG1 = 0x15e4;
    SCRATCH_REG2 = 0x15e8;
    SCRATCH_REG3 = 0x15ec;
    SCRATCH_REG4 = 0x15f0;
    SCRATCH_REG5 = 0x15f4;
    // Only six are documented. ATI's driver for Mac OS X uses eight.
    SCRATCH_REG6 = 0x15f8;
    SCRATCH_REG7 = 0x15fc;
    DST_LINE_START = 0x1600;
    DST_LINE_END = 0x1604;
    DST_LINE_PATCOUNT = 0x1608;
    SC_LEFT = 0x1640 writable 0x0000_bfff;
    SC_RIGHT = 0x1644 writable 0x0000_bfff;
    SC_TOP = 0x1648 writable 0x0000_bfff;
    SC_BOTTOM = 0x164c writable 0x0000_bfff;
    SRC_SC_RIGHT = 0x1654 writable 0x0000_bfff;
    SRC_SC_BOTTOM = 0x165c writable 0x0000_bfff;
    // Guess: forward in both directions
    DP_CNTL = 0x16c0 reset 0x0000_0003;
    DP_DATATYPE = 0x16c4;
    DP_MIX = 0x16c8;
    DP_WRITE_MASK = 0x16cc reset 0xffff_ffff;
    DP_CNTL_XDIR_YDIR_YMAJOR = 0x16d0;
    DEFAULT_OFFSET = 0x16e0;
    DEFAULT_PITCH = 0x16e4;
    // Guess: no limits
    DEFAULT_SC_BOTTOM_RIGHT = 0x16e8 reset 0x1fff_1fff;
    SC_TOP_LEFT = 0x16ec;
    SC_BOTTOM_RIGHT = 0x16f0;
    SRC_SC_BOTTOM_RIGHT = 0x16f4;
    // Guesses as well: bit 0 for macro tiles, bit 1 for micro tiles. The driver
    // writes them after the pitch.
    DST_TILES = 0x1700;
    SRC_TILES = 0x1704;
    DST_PIPE_CONFIG = 0x170c;
    // Busy flushing in the highest bit: never
    DSTCACHE_CTLSTAT = 0x1714 writable 0x7fff_ffff;
    WAIT_UNTIL = 0x1720;
    ISYNC_CNTL = 0x1724;
    RBBM_GUICNTL = 0x172c;
    HOST_DATA0 = 0x17c0 writable 0;
    HOST_DATA1 = 0x17c4 writable 0;
    HOST_DATA2 = 0x17c8 writable 0;
    HOST_DATA3 = 0x17cc writable 0;
    HOST_DATA4 = 0x17d0 writable 0;
    HOST_DATA5 = 0x17d4 writable 0;
    HOST_DATA6 = 0x17d8 writable 0;
    HOST_DATA7 = 0x17dc writable 0;
    HOST_DATA_LAST = 0x17e0 writable 0;
    // The same as those without the letter
    DST_PITCH_OFFSET_C = 0x1c80;
    DP_GUI_MASTER_CNTL_C = 0x1c84;
    SC_TOP_LEFT_C = 0x1c88;
    SC_BOTTOM_RIGHT_C = 0x1c8c;
}

/// Ports for commands that the processor writes itself: the main stream, and
/// both kinds of buffers
pub(super) const CP_CSQ_APER_PRIMARY: std::ops::Range<u32> = 0x1000..0x1200;
pub(super) const CP_CSQ_APER_INDIRECT: std::ops::Range<u32> = 0x1200..0x1400;

/// Bytes with registers. All of them are there twice.
pub const BYTES: u32 = 0x8000;

pub(super) fn find(address: u32) -> Option<&'static Register> {
    let found = ALL.binary_search_by_key(&address, |register| register.address);
    found.ok().map(|n| &ALL[n])
}

/// The name of a register, for reports
pub fn name(address: u32) -> Option<&'static str> {
    find(address).map(|register| register.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_are_in_order() {
        assert!(ALL.is_sorted_by(|a, b| a.address < b.address));
        assert!(ALL.iter().all(|r| r.address % 4 == 0 && r.address < BYTES));
        assert!(ALL.iter().all(|r| !(0x2000..0x5000).contains(&r.address)));
        assert!(ALL.iter().all(|r| r.reset & !r.writable == 0));
    }
}
