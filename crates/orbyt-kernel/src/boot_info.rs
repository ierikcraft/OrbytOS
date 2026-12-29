use orbyt_gfx::PixelFormat;

pub const MAX_MEMORY_REGIONS: usize = 64;
pub const MAX_OTHER_SCREENS: usize = 4;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FramebufferInfo {
    pub base: u64,
    pub size: usize,
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub pixel_format: PixelFormat,
}

impl FramebufferInfo {
    pub const NONE: Self = Self { base: 0, size: 0, width: 0, height: 0, stride: 0, pixel_format: PixelFormat::Bgrx };
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MemoryRegion {
    pub base: u64,
    pub length: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct BootInfo {
    pub framebuffer: FramebufferInfo,
    pub regions: [MemoryRegion; MAX_MEMORY_REGIONS],
    pub region_count: usize,
    pub total_ram_bytes: u64,
    pub heap_base: u64,
    pub heap_size: usize,
    /// A free 4 KiB page below 1 MiB (0 if none) where the kernel places the real-mode
    /// start-up code for the other CPU cores.
    pub ap_trampoline_page: u64,
    /// Physical address of the ACPI RSDP from the UEFI configuration table (0 if none).
    pub acpi_rsdp: u64,
    /// The other screens (HDMI, another graphics card), which show the same picture.
    pub others: [FramebufferInfo; MAX_OTHER_SCREENS],
    pub other_count: usize,
    /// Unique GUID of the boot partition this system was started from (zeros if unknown), and
    /// whether it is on a USB disk. See `persist`.
    pub boot_part: [u8; 16],
    pub boot_usb: bool,
    /// Starts in a row, with this one, that have not got to a working screen (0: not counted).
    /// See `guard`.
    pub starts: u8,
    /// UEFI's runtime services (0 without 64-bit UEFI).
    pub efi_runtime: u64,
}

impl BootInfo {
    pub const fn empty() -> Self {
        Self {
            framebuffer: FramebufferInfo::NONE,
            regions: [MemoryRegion { base: 0, length: 0 }; MAX_MEMORY_REGIONS],
            region_count: 0,
            total_ram_bytes: 0,
            heap_base: 0,
            heap_size: 0,
            ap_trampoline_page: 0,
            acpi_rsdp: 0,
            others: [FramebufferInfo::NONE; MAX_OTHER_SCREENS],
            other_count: 0,
            boot_part: [0; 16],
            boot_usb: false,
            starts: 0,
            efi_runtime: 0,
        }
    }
}
