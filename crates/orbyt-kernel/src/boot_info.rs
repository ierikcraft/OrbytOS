use orbyt_gfx::PixelFormat;

pub const MAX_MEMORY_REGIONS: usize = 64;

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
}

impl BootInfo {
    pub const fn empty() -> Self {
        Self {
            framebuffer: FramebufferInfo {
                base: 0,
                size: 0,
                width: 0,
                height: 0,
                stride: 0,
                pixel_format: PixelFormat::Bgrx,
            },
            regions: [MemoryRegion { base: 0, length: 0 }; MAX_MEMORY_REGIONS],
            region_count: 0,
            total_ram_bytes: 0,
            heap_base: 0,
            heap_size: 0,
            ap_trampoline_page: 0,
            acpi_rsdp: 0,
        }
    }
}
