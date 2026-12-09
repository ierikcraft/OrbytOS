#pragma once
#include <stdint.h>
/* rbx rbp rdi rsi r12 r13 r14 r15 rsp rip + xmm6..xmm15 (16 bytes each) + mxcsr */
typedef uint64_t jmp_buf[32] __attribute__((aligned(16)));
int setjmp(jmp_buf env) __attribute__((returns_twice));
_Noreturn void longjmp(jmp_buf env, int val);
