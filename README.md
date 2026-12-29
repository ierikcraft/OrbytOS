# OrbytOS 1.0 ("Aether")

Sistema operativo real **bare-metal x86_64** escrito desde cero en Rust (`#![no_std]` + `alloc`, sin dependencias de `std`), con arranque directo mediante **UEFI** y entorno gráfico minimalista inspirado en macOS.

## Arquitectura

- `crates/orbyt-boot` — Entrada UEFI (`efi_main`), selección de modo gráfico GOP (`1280×800`, 32 bpp), lectura del mapa de memoria UEFI, captura del estado ACPI/CPUID y salto tras `ExitBootServices()` a la pila propia del kernel.
- `crates/orbyt-kernel` — Kernel bare-metal `x86_64`:
  - UART COM1 (`0x3F8`) y registro persistente `/System/Kernel/boot.log`
  - `GDT` + `TSS` de 64 bits con `IST1` dedicada, `IDT` de 256 vectores y stubs ISR con preservación SSE (`fxsave`/`fxrstor`)
  - APIC/PIC, temporizador PIT 8254 a `250 Hz`, reloj CMOS RTC con corrección por offset Unix y cliente **SNTP v4 (`net::ntp`)**
  - Multiprocesador **SMP** (arranque de núcleos AP mediante INIT-SIPI-SIPI) y planificador apropiativo de hilos (`thread`)
  - Almacenamiento persistente sobre `OrbytFS` con soporte **AHCI SATA**, **NVMe SSD** y **USB Mass Storage** (`persist`; busca el disco de OrbytOS entre todos los conectados), además de lectura de volúmenes **USB FAT32** (`fat32` con LFN VFAT)
  - Red Ethernet (Intel e1000/PCH/igb/igc, Realtek RTL8111/8168/8125 y adaptadores USB; DHCP / ARP / IPv4 / TCP / UDP / DNS / TLS / HTTP), audio (HDA y USB), USB (xHCI con hubs / HID / Mass Storage / UVC / red / audio)
  - Primitivas criptográficas `SHA-256`, `HMAC-SHA256` y `PBKDF2-HMAC-SHA256` (`random`) para protección de contraseñas y sesiones
- `crates/orbyt-gfx` — Motor gráfico 2D por software con suavizado SDF (esquinas redondeadas, círculos, sombras suaves, *frosted glass*), codificación/decodificación PNG, JPEG, GIF, BMP y WebP, fuentes bitmap anti-aliased y fondos procedurales.
- `crates/orbyt-ui` — Gestor de ventanas con semáforos, snap de ventanas por bordes o teclado (`Ctrl+Alt+Flechas`), captura de pantalla (`F12` / `Ctrl+Shift+3`), barra de menú superior, Dock, Launchpad, Spotlight, asistente **RionAI**, pantalla de bloqueo, **Centro de Notificaciones** y SDK **`NotificationKit`** para apps OrbytScript (`.orb` / `.orp`), junto a **22 aplicaciones integradas**:
  - **Explorer** (archivos sobre `OrbytFS` + montaje USB FAT32 en `/Volumes/USB`, ocultos `Ctrl+H`, propiedades `Ctrl+I`)
  - **Orbit** (navegador multi-pestaña con motor HTML/CSS propio `OrbitEngine`, QuickJS + JavaKit, marcadores e historial persistentes, búsqueda `Ctrl+F`)
  - **Terminal** (`OrbytShell` con comandos UNIX/OrbytOS, `ntp`, `kit`, historial, scripts e instalación `.orp`)
  - **Notas** (editor multi-nota con selección, portapapeles, `Ctrl+Z`/`Ctrl+Y` y búsqueda `Ctrl+F`)
  - **Calculadora** (modos Básica y Científica `no_std` con historial)
  - **Fotos** (visor con decodificación bajo demanda, rotación 90°, y reproductor de vídeo MJPEG `.avi`)
  - **Cámara (LookIn)** (vista previa y captura de foto/vídeo MJPEG `.avi`)
  - **Reloj** (reloj mundial, alarmas persistentes con notificación, cronómetro y temporizador)
  - **Calendario**, **Tareas**, **Post-its**, **Conversor** y **Audiox**
  - **Craft Studio** (IDE OrbytScript `.orb` / `.orp` con `Ctrl+Z`/`Ctrl+Y`, vista previa en vivo y soporte `NotificationKit`)
  - **Dolphin** (tienda e instalador de paquetes `.orp` con notificaciones al completar descargas)
  - **Monitor de Actividad** (Procesos, Memoria, Bus PCI/Hardware y pestaña Hilos/SMP)
  - **Ajustes del Sistema** (OrbytAccount, Red, Bluetooth, Compartir/OrbytDrop, Apariencia, Fondo, Pantalla, Sonido + No molestar, Barra de menús y energía —fecha, segundos, vista previa de avisos, apagado de pantalla—, **Accesibilidad**, Idioma + sincronización NTP, Ratón y Teclado, Seguridad PBKDF2-SHA256, Almacenamiento y copias, y Sistema)
  - **Accesibilidad**: aumentar contraste, reducir transparencia, cursor de texto grueso, filtros de color (grises, invertir, protanopía, deuteranopía, tritanopía) con intensidad, puntero ×1,5/×2, lupa junto al puntero (×2–×4), reducir movimiento y destello de pantalla en alertas
  - **OrbytDrop** (estilo AirDrop sobre PocketBase: dispositivos cercanos con la misma red de cuentas, envío a cualquier OrbytAccount por correo, visibilidad Nadie/Contactos/Todos, archivos de hasta 25 MiB troceados; también desde Explorer → «Enviar con OrbytDrop…»; cada envío hay que aceptarlo y se guarda en `~/Downloads`)
  - **Copias de Seguridad** (archivos de usuario y ajustes cifrados con AES-256-GCM y una clave PBKDF2-SHA256 de tu contraseña, guardados en una partición GPT aparte del sistema que formatear OrbytOS no borra; restauración selectiva de archivos y/o ajustes, recordatorio semanal)
  - **Tiempo** (Open-Meteo: estado actual, 24 horas, 7 días, sensación, humedad, viento, amanecer/atardecer; búsqueda de ciudades y °C/°F)
  - **EmojiKit**: selector de emojis del sistema (`Ctrl+Alt+Espacio` o `Alt+.`) con búsqueda en español, recientes y 780 emojis a color que se dibujan en cualquier texto; las apps OrbytScript lo abren con `EmojiKit.open()` y leen la elección con `EmojiKit.picked()`
  - **Compresor y ZipKit**: abre `.zip` con doble clic, extrae todo o solo lo marcado y comprime desde el clic derecho de Explorer y del escritorio; en la Terminal, `zip` y `unzip`; las apps OrbytScript usan `ZipKit.create()`, `ZipKit.extract()`, `ZipKit.list()` y `ZipKit.read()`. No abre ZIP con contraseña
  - **Oreo** y **Phone Mirror**
  - **TranslateKit** (la app de **Soli**: sin terminal, su consola solo admite `apt` —paquetes reales de Alpine Linux 3.25; `apt upgrade` actualiza los ya instalados— y `curl`; pestaña Soli para activarla o desactivarla)
- **Soli** (*Separated Orbyt Linux Instance*, `crates/soli`): módulo aparte del kernel que ejecuta programas de Linux x86-64 en ring 3, con hilos (`clone`/`futex`) y procesos (`fork`, `execve`, `wait4`, tuberías y señales; los procesos se turnan intercambiando su memoria), memoria compartida (`MAP_SHARED`, `memfd_create`, `/dev/shm`, SysV `shm*`, futex entre procesos), `epoll`, `eventfd`, sockets (AF_UNIX con paso de descriptores; TCP cliente y DNS sobre la red de OrbytOS) y un servidor gráfico Wayland propio (`crates/soli/src/wl.rs`): los programas con ventanas corren en su propio hilo del kernel, junto al escritorio, y cada ventana de Linux es una ventana de OrbytOS. apt ejecuta los scripts y triggers de los paquetes. Sin límite de tamaño por instalación. Memoria como Linux: reservas de espacio de direcciones sin RAM (`mmap` PROT_NONE grandes) y memoria a cero bajo demanda (el kernel asigna cada página en su primer fallo de página, `usermode::map_lazy`), protección de escritura de cara a las llamadas al sistema, `/proc/self/exe` y `/proc/self/fd`, permisos de `mkdir`/`chmod`. Memoria compartida coherente: todas las proyecciones `MAP_SHARED` de un mismo archivo muestran el mismo bloque de memoria (`usermode::map_alias`), los descriptores abiertos de un archivo comparten sus bytes (`fsync`, `rename` y `unlink` con archivos abiertos se comportan como en Linux) y cada archivo tiene su propia identidad aunque se reutilice el nombre. Si un paquete trae fontconfig y no hay ninguna fuente, apt añade `font-dejavu`. Chromium (177 paquetes, ~28 s de instalación) funciona en modo de un solo proceso sin GPU: carga y dibuja páginas reales por HTTPS (example.com, Wikipedia). Chromium está en el Dock y el Launchpad (icono de Chromium con la insignia de TranslateKit): si no está instalado, TranslateKit lo instala y lo abre; sus ventanas llevan su icono en el Dock.
- **Kits para Linux y Windows** (`crates/soli/src/kits.rs`): los programas de Soli y WSoli usan los Kits de OrbytOS con las interfaces que ya conocen: CameraKit es una cámara V4L2 (`/dev/video0`), MicroKit un dispositivo ALSA de grabación (`/dev/snd/pcmC0D0c`), ClipboardKit el portapapeles de Wayland, NotificationKit `org.freedesktop.Notifications` por un D-Bus propio (`dbus.rs`) y FileKit las carpetas del usuario en la carpeta personal, `xdg-open` y «Mostrar en carpeta». Para guiones: `orbyt open|notify|copy|paste` (`/dev/orbyt`). Permisos en TranslateKit › Kits. Los programas de Linux y de Windows corren a la vez en la misma sesión, cada uno con su memoria (`mm::join`).
- **Disco de 4 GiB** (`tools/make_disk_image.py`, imagen dispersa): la partición de datos ocupa casi todo el disco salvo 1 GiB final para la partición «ORBYTOS BACKUP» de las copias de seguridad (`orbyt-kernel/src/backupvol.rs`; al regenerar la imagen se conservan las copias que ya hubiera) y el almacén (`persist.rs`) usa la mitad para cada copia; cada registro guarda el tamaño de sus copias, así que los datos del formato anterior de 256 MiB se migran solos. El montón del kernel usa hasta 3,5 GiB de RAM (los archivos se guardan en memoria). El kernel solo expone una «ABI externa» genérica (`usermode::set_foreign_abi`); Soli guarda su árbol Linux en `~/.soli` y se puede desactivar

## IA local (opcional)

RionAI puede contestar con **RionSilicon Aero** (4B, [OpenRion/Aero](https://huggingface.co/OpenRion/Aero), Apache 2.0) sin salir del equipo. Se activa y se descarga aparte (2,5 GB), en el asistente de configuración o en *Ajustes → Inteligencia artificial*.

- Motor propio en C (`crates/orbyt-ui/aero/aero.c`): lee el GGUF (Q4_K / Q6_K / Q8_0) y calcula con AVX2 en varios núcleos.
- La descarga va por trozos en varios hilos, se puede pausar y sigue tras reiniciar; solo se usa si su SHA-256 coincide.
- El modelo vive al final de la partición de datos (`orbyt-kernel/src/modelvol.rs`), aparte de los archivos: `make_disk_image.py` lo conserva.
- Necesita AVX2 y 4 GB de RAM (mejor 8 GB: ocupa unos 3 GB mientras contesta).

### App RionAI

Chat con varias conversaciones guardadas (`crates/orbyt-ui/src/apps/rionai.rs`). El modelo se elige arriba o con `Ctrl+M`:

- **En este equipo**: Aero (4B, 2,5 GB) y [Kryon Mini](https://huggingface.co/OpenRion/Kryon) (14B, 15,7 GB). Kryon solo se ofrece con más de 16 GB de RAM y un disco de al menos 48 GB: `python tools/make_disk_image.py --disk-gb 48` amplía el disco conservando los datos (y después mantiene ese tamaño). Solo hay un modelo en memoria a la vez.
- **Online**: RionBolt A8, A8 Mini, B1 y Mitic. Requieren conexión y vincular el equipo con rionai.xyz (la app enseña el código).

## Atajos de teclado principales

| Atajo | Acción |
| --- | --- |
| `Ctrl+Espacio` / `Alt+Espacio` | Abrir o cerrar Spotlight |
| `Alt+Tab` | Cambiar ventana activa |
| `Ctrl+Alt+Izquierda` / `Derecha` / `Arriba` | Ajustar ventana (mitad izquierda, derecha o maximizar) |
| `F12` / `Ctrl+Shift+3` | Guardar captura de pantalla PNG en `/Users/orbyt/Pictures` |
| `Ctrl+W` / `Ctrl+Q` | Cerrar ventana activa |
| `Ctrl+Alt+L` (`Ctrl+L` fuera de Terminal) | Bloquear pantalla |
| `Ctrl+S` (Notas) | Guardar archivo en `OrbytFS` |
| `Ctrl+Z` / `Ctrl+Y` (Notas, Craft) | Deshacer / Rehacer |
| `Ctrl+F` (Notas, Orbit) | Buscar texto en el documento o página |
| `Ctrl+H` / `Ctrl+I` (Explorer) | Mostrar archivos ocultos / Propiedades del elemento |
| `Ctrl+H` (Orbit) | Abrir historial (`orbyt://history`) |
| `Ctrl+Alt+Espacio` / `Alt+.` | Selector de emojis (EmojiKit) |
| `Ctrl+Alt+Z` | Activar o desactivar la lupa (`Ctrl+Alt+` `+` / `-` cambia el aumento) |
| `Ctrl+Alt+8` | Invertir colores |

## Compilar y ejecutar

```powershell
cargo build --release
```

### Con VirtualBox (recomendado)
```powershell
.\run-vbox.ps1
```

### Con QEMU + OVMF
```powershell
.\run.ps1
```

## Publicar una actualización

```powershell
python tools\publish_update.py 1.1.0 "Primera novedad" "Segunda novedad"
```

Compila, sube el sistema a Cloud Storage de OxtraCloud, comprueba que se descarga bien y escribe `orbytos-update.txt` en el repositorio `ErikCDN`. Al hacer push de ese repositorio (o añadiendo `--push` al comando) queda en `https://cdn.erikhub.com/orbytos-update.txt`. Cada OrbytOS lo comprueba al minuto de arrancar y cada 6 horas, avisa con una notificación y la instala desde **Ajustes › Actualización de software**.

- **El txt** es un JSON con la versión, las novedades y el enlace de descarga (`url`, y `mirror` por si falla el primero). Los enlaces se pueden cambiar a mano; el resto va firmado y, si se toca, OrbytOS lo rechaza.
- **Clave de OxtraCloud:** guarda la clave de Cloud Storage (`oxfs_…`) en `%USERPROFILE%\.orbytos\oxtracloud-storage-key.txt`. Sin ella, el comando deja el archivo en `build\updates`, lo subes tú desde la consola de OxtraCloud y pegas el enlace.
- **Descarga:** se usa `s.erikhub.com`, que no pasa por Vercel. `oxtracloud.com` sí pasa y queda de reserva.
- **Firma:** el JSON va firmado (ECDSA P-256) y contiene el SHA-256 de la descarga. La clave privada está en `%USERPROFILE%\.orbytos\update-signing-key.pem`: haz una copia y no la subas a ningún sitio. Sin ella, los equipos ya instalados no aceptarán más actualizaciones.
- **Instalación** (`orbyt-kernel/src/bootvol.rs`): el sistema nuevo se escribe al lado del actual en la partición de arranque, se relee para comprobarlo y se activa escribiendo un solo sector. El anterior queda como `BOOTPREV.EFI`. La partición de datos no se toca.
- **Vuelta atrás** (`orbyt-boot/src/trial.rs`): si el sistema nuevo no llega al escritorio en 3 arranques, vuelve el anterior y OrbytOS avisa.
- **OrbytOS Web** no usa esto: se actualiza con `tools\build_web.ps1`.
- **PC con BIOS o UEFI de 32 bits:** sus cargadores (`tools/bios`) también cuentan los arranques y vuelven atrás. Los cargadores no se actualizan: son los que puso la imagen.
- **Límite:** en los discos creados antes de diciembre de 2026, `BOOTX64.EFI` puede ocupar como mucho 26 MB, porque la partición de arranque es de 55 MB. En los nuevos es de 512 MB. El firmware de Wi‑Fi (`FIRMWARE.PAK`) no va en las actualizaciones.

## Arrancar en un PC real

```powershell
cargo build --release
python tools\make_usb_image.py               # build\OrbytOS-USB.img
python tools\make_usb_image.py --installer   # build\OrbytOS-Instalador.img
powershell -ExecutionPolicy Bypass -File tools\make_usb.ps1              # como administrador; borra la memoria USB elegida
powershell -ExecutionPolicy Bypass -File tools\make_usb.ps1 -Installer
```

| Imagen | Qué hace | Memoria USB |
|---|---|---|
| **OrbytOS-Instalador** (la normal) | Arranca un instalador: eliges un disco interno del PC, **lo borra entero** e instala OrbytOS en él. Después el PC arranca sin la memoria | 1 GB o más |
| **OrbytOS-USB** | OrbytOS se ejecuta y guarda en la propia memoria. Los discos del PC no se tocan, aunque alguno tenga otro OrbytOS | 8 GB o más, siempre enchufada |

La forma fácil de grabarlas es `build\OrbytOS USB.exe`, que lleva las dos imágenes dentro y funciona en cualquier PC con Windows 10 u 11. Se crea con `python tools\build_usb_app.py`, después de generar las imágenes: hay que repetirlo cuando cambien.

Las dos se actualizan desde **Ajustes › Actualización de software**: cada OrbytOS actualiza el disco del que ha arrancado.

Hace falta un PC de 64 bits, Intel o AMD, y **Secure Boot desactivado**. Las dos memorias arrancan con UEFI y en los PC antiguos que solo tienen BIOS (`tools/bios`).

- **Cuál es su disco** (`persist.rs`): el cargador pasa el identificador de la partición de arranque, y el sistema solo usa el disco que la tiene. Cada imagen y cada instalación llevan uno propio.
- **Instalador** (`orbyt-kernel/src/install.rs`, `orbyt-ui/src/installer.rs`): solo ofrece discos internos (SATA, NVMe, IDE y eMMC) de 8 GB o más con sectores de 512 bytes. Escribe la tabla de particiones al final y relee todo lo que escribe. Al reiniciar añade OrbytOS a la lista de arranque del PC (`efi_vars.rs`). Si algo falla, el registro de arranque queda en `BOOTLOG.TXT`, en la primera partición de la memoria.

Probado = en VirtualBox. «Sin probar» = escrito según la especificación, sin haberlo visto aún con un aparato delante.

| Parte | Funciona con | Estado |
|---|---|---|
| Arranque | UEFI de 64 bits; UEFI de 32 bits con procesador de 64; BIOS antigua o modo «Legacy/CSM» (512 MB de RAM o más) | Probado. Por BIOS o UEFI de 32 bits, una actualización que falle no vuelve sola a la versión anterior |
| Pantalla | Cualquier gráfica con UEFI (GOP) o VBE de 32 bits, sin aceleración 3D por GPU | Probado |
| Varias pantallas (HDMI, DisplayPort) | La misma imagen en todas las que encienda el firmware. Hay que conectarlas antes de encender el PC | Probado con una segunda pantalla simulada; con un monitor de verdad, sin probar |
| Discos | SATA (AHCI), IDE, NVMe, USB (Bulk-Only) | Probado; eMMC y tarjetas SD, NVMe tras Intel VMD, SATA de Intel en modo RAID y más de 2 TB por USB, sin probar |
| Controladores USB | xHCI (3.x), EHCI (2.0), OHCI (1.1) | Probado; UHCI (1.1 de Intel y VIA), sin probar. En EHCI, OHCI y UHCI no van cámaras ni sonido USB |
| Teclado y ratón | PS/2, USB | Probado; receptores inalámbricos, tabletas y pantallas táctiles, sin probar. Los touchpads PS/2 van como ratón, sin gestos |
| Touchpad | De precisión, por I2C (Intel, AMD; la dirección la da el ACPI del portátil) o USB: mover, tocar, arrastrar, desplazar con dos dedos, clic derecho con dos dedos | Gestos probados con informes simulados; con un touchpad de verdad, sin probar |
| Wi-Fi | Intel AX200, AX201, AX210 y AX211; Realtek RTL8821CE, RTL8822BE y RTL8822CE; MediaTek MT7921 y MT7922 (también AMD RZ608 y RZ616); Qualcomm QCA6174, QCA6164 y QCA9377. Redes abiertas y WPA2 (o WPA2/WPA3 mixtas), hasta unos 20-25 Mbit/s | Claves y conexión probadas con tarjetas simuladas; con una de verdad, sin probar ninguna. Las redes solo WPA3 y las de empresa no van |
| Bluetooth | Adaptadores USB y los de las tarjetas Intel: ratones y teclados | Búsqueda probada con un chip Intel de verdad; emparejar un ratón o un teclado y cargar el firmware del chip, sin probar. Sin sonido |
| Batería | La de cualquier portátil que la describa en su ACPI | Probado en VirtualBox y con las tablas de un portátil Acer |
| Brillo | La luz de la pantalla, con gráfica Intel o por el firmware; si no, se oscurece la imagen | Sin probar |
| Teclas especiales | Volumen, silencio, brillo y botón de encendido, por PS/2, ACPI, USB y Bluetooth | Volumen y botón de encendido, probados; el resto, sin probar |
| Tapa | Al cerrarla se apaga la luz de la pantalla (gráfica Intel). No hay suspensión | Sin probar |
| Sonido | HD Audio analógico, AC'97 | Probado; auriculares y altavoces USB (UAC 1 y 2), sin probar |
| Sonido por HDMI y DisplayPort | Suena a la vez que los altavoces, si la gráfica lo deja encendido | Sin probar. En NVIDIA y AMD depende del firmware |
| Red por cable | Intel e1000, VirtIO | Probado; Intel PCH/I210/I225, Realtek (también RTL8139), adaptadores USB (ECM, NCM) y móviles Android (RNDIS), sin probar |
| Hubs y docks USB | USB 2 y 3 | Sin probar |
| Cámara | UVC | Sin probar en esta versión |

No funciona: otras tarjetas Wi-Fi (Intel anteriores a la AX200, como 7260, 8265 o 9260; Wi-Fi 7; Realtek RTL8723, RTL8851 y RTL8852; Broadcom; Atheros más antiguas), suspender, lector de huellas, aceleración 3D de NVIDIA/AMD/Intel, enchufar un monitor con el PC ya encendido, escritorio extendido, conjuntos RAID de varios discos, red por cable Broadcom o Atheros, procesadores de 32 bits, iPhone como módem.
