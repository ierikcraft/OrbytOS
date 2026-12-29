// OrbytOS start-up on PCs without UEFI. The BIOS loads the first sector of the disk (.mbr) at
// 0x7C00; that one loads the loader (.start and loader.c, right after the partition table) at
// 0x8000, which goes on in 32 bits. See loader.c.

    .section .mbr, "ax"
    .code16
    .globl _mbr
_mbr:
    cli
    xorw %ax, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movw $0x7C00, %sp
    sti
    cld
    ljmp $0, $1f
1:  movb %dl, drive0
    movb $0x41, %ah             // are 64-bit sector numbers supported?
    movw $0x55AA, %bx
    int $0x13
    jc fail
    movb $0x42, %ah
    movb drive0, %dl
    movw $packet, %si
    int $0x13
    jc fail
    movb drive0, %dl
    ljmp $0, $_start
fail:
    movw $text, %si
2:  lodsb
    testb %al, %al
    jz 3f
    movb $0x0E, %ah
    movw $7, %bx
    int $0x10
    jmp 2b
3:  hlt
    jmp 3b
text:   .asciz "OrbytOS: el disco no se puede leer"
drive0: .byte 0
    .balign 4
packet: .byte 16, 0
    .word 64                    // 32 KiB from sector 34
    .word 0, 0x800
    .quad 34

    .section .start, "ax"
    .globl _start
_start:
    cli
    movb %dl, boot_drive
    movw $0x2401, %ax           // memory over 1 MiB (A20): the BIOS way, then the fast way
    int $0x15
    inb $0x92, %al
    testb $2, %al
    jnz 1f
    orb $2, %al
    andb $0xFE, %al
    outb %al, $0x92
1:  cli
    lgdtl gdtr
    movl %cr0, %eax
    orb $1, %al
    movl %eax, %cr0
    ljmpl $0x08, $2f
    .code32
2:  movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movw %ax, %fs
    movw %ax, %gs
    movl $0x1F000, %esp
    call loader
3:  hlt
    jmp 3b

// void bios(int number, struct regs *r): calls a BIOS service in real mode.
    .globl bios
bios:
    pushal
    movl 36(%esp), %eax
    movb %al, number
    movl 40(%esp), %esi
    movl %esi, regs_at
    movl $regs, %edi
    movl $10, %ecx
    rep movsl
    movl %esp, saved_esp
    ljmp $0x18, $1f
    .code16
1:  movw $0x20, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movl %cr0, %eax
    andb $0xFE, %al
    movl %eax, %cr0
    ljmp $0, $2f
2:  xorw %ax, %ax
    movw %ax, %ds
    movw %ax, %ss
    movw $0x7000, %sp
    lidtl ivt
    movl regs+4, %ebx
    movl regs+8, %ecx
    movl regs+12, %edx
    movl regs+16, %esi
    movl regs+20, %edi
    movl regs+24, %ebp
    movw regs+32, %es
    pushl regs
    movw regs+28, %ds
    popl %eax
    sti
    .byte 0xCD
number: .byte 0
    cli
    pushfl                      // the answer's carry flag, before anything changes it
    pushw %ds
    pushl %eax
    xorw %ax, %ax
    movw %ax, %ds
    popl regs
    popw regs+28
    movl %ebx, regs+4
    movl %ecx, regs+8
    movl %edx, regs+12
    movl %esi, regs+16
    movl %edi, regs+20
    movl %ebp, regs+24
    movw %es, regs+32
    popl regs+36
    cld
    lgdtl gdtr
    movl %cr0, %eax
    orb $1, %al
    movl %eax, %cr0
    ljmpl $0x08, $3f
    .code32
3:  movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movw %ax, %fs
    movw %ax, %gs
    movl saved_esp, %esp
    movl $regs, %esi
    movl regs_at, %edi
    movl $10, %ecx
    rep movsl
    popal
    ret

// void enter64(u32 pml4, u32 entry, u32 info, u32 magic): 64-bit mode, and off to the system.
    .globl enter64
enter64:
    movl 8(%esp), %esi
    movl 12(%esp), %edi
    movl 16(%esp), %ebx
    movl 4(%esp), %eax
    movl %eax, %cr3
    movl %cr4, %eax
    orl $0x620, %eax            // PAE, SSE
    movl %eax, %cr4
    movl $0xC0000080, %ecx
    rdmsr
    orl $0x100, %eax
    wrmsr
    movl %cr0, %eax
    andl $~0xC, %eax            // floating point present
    orl $0x80000023, %eax
    movl %eax, %cr0
    ljmpl $0x28, $1f
    .code64
1:  movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movw %ax, %fs
    movw %ax, %gs
    movl $0x1EFE0, %esp
    movl %ebx, %ecx
    movl %edi, %edx
    movl %esi, %eax
    call *%rax
2:  hlt
    jmp 2b

    .balign 8
gdt:
    .quad 0
    .quad 0x00CF9A000000FFFF    // 08: 32-bit code
    .quad 0x00CF92000000FFFF    // 10: data
    .quad 0x00009A000000FFFF    // 18: 16-bit code
    .quad 0x000092000000FFFF    // 20: 16-bit data
    .quad 0x00AF9A000000FFFF    // 28: 64-bit code
gdtr:
    .word gdtr - gdt - 1
    .long gdt
ivt:
    .word 0x3FF
    .long 0
    .globl boot_drive
boot_drive: .byte 0
    .balign 4
regs:   .fill 10, 4, 0
regs_at: .long 0
saved_esp: .long 0
