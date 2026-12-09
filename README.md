# OrbytOS 1.0 ("Aether")

Sistema operativo real **bare-metal x86_64** escrito desde cero en Rust (`#![no_std]` + `alloc`, sin dependencias externas), con arranque directo mediante **UEFI** y entorno gráfico minimalista inspirado en macOS.

## Arquitectura

- `crates/orbyt-boot` — Entrada UEFI (`efi_main`), selección de modo gráfico GOP (`1280×800`, 32 bpp), lectura del mapa de memoria UEFI, salida limpia mediante `ExitBootServices()` y salto a pila propia del kernel de 256 KiB.
- `crates/orbyt-kernel` — Kernel bare-metal x86_64:
  - UART COM1 (`0x3F8`) y registro `/System/Kernel/boot.log`
  - `GDT` + `TSS` de 64 bits con pila `IST1` dedicada para Double Fault
  - `IDT` de 256 vectores y stubs ISR en ensamblador `x86_64` con preservación SSE (`fxsave`/`fxrstor`)
  - Controlador PIC 8259A, temporizador PIT 8254 a `250 Hz` y reloj CMOS RTC
  - Escáner del bus PCI y lectura de `CPUID`
  - Controlador `8042 PS/2` para teclado Set-1 y ratón con colas circulares lock-free
  - Asignador dinámico de memoria (`#[global_allocator]`) sobre 64 MiB de RAM convencional
  - Sistema de archivos jerárquico en memoria `OrbytFS` y tabla de procesos
- `crates/orbyt-gfx` — Motor gráfico 2D por software con suavizado SDF (esquinas redondeadas, círculos, sombras suaves, efecto *frosted glass*), fondos procedurales y fuentes bitmap anti-aliased.
- `crates/orbyt-ui` — Gestor de ventanas con semáforos macOS, barra de menú superior, Dock flotante, iconos de escritorio, búsqueda Spotlight, pantalla de bloqueo y 7 aplicaciones nativas:
  - **Explorer** (explorador de archivos sobre `OrbytFS`)
  - **Orbit** (navegador multi-pestaña con motor HTML propio para `orbyt://` y `file://`)
  - **Terminal** (`OrbytShell` con `neofetch`, `lspci`, `mem`, `ps`, `ls`, `cat`, `tree`, `theme`, etc.)
  - **Notas**
  - **Calculadora**
  - **Monitor de Actividad**
  - **Ajustes del Sistema**

## Atajos de teclado

| Atajo | Acción |
| --- | --- |
| `Ctrl+Espacio` / `Alt+Espacio` | Abrir o cerrar Spotlight |
| `Alt+Tab` | Cambiar ventana activa |
| `Ctrl+W` / `Ctrl+Q` | Cerrar ventana activa |
| `Ctrl+Alt+L` (`Ctrl+L` fuera de Terminal) | Bloquear pantalla |
| `Ctrl+S` (en Notas) | Guardar archivo en `OrbytFS` |

## Compilar y ejecutar

### Con VirtualBox (recomendado)
```powershell
.\run-vbox.ps1
```

### Con QEMU + OVMF
```powershell
.\run.ps1
```
