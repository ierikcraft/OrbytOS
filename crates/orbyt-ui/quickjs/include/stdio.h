#pragma once
#include <stddef.h>
#include <stdarg.h>
typedef struct orbyt_FILE FILE;
extern FILE *const orbyt_stdout;
extern FILE *const orbyt_stderr;
#define stdout orbyt_stdout
#define stderr orbyt_stderr
#define stdin ((FILE *)0)
#define EOF (-1)
int vsnprintf(char *buf, size_t n, const char *fmt, va_list ap);
int snprintf(char *buf, size_t n, const char *fmt, ...);
int sprintf(char *buf, const char *fmt, ...);
int vfprintf(FILE *f, const char *fmt, va_list ap);
int fprintf(FILE *f, const char *fmt, ...);
int printf(const char *fmt, ...);
int vprintf(const char *fmt, va_list ap);
int putchar(int c);
int fputc(int c, FILE *f);
int putc(int c, FILE *f);
int fputs(const char *s, FILE *f);
int puts(const char *s);
size_t fwrite(const void *p, size_t sz, size_t n, FILE *f);
int fflush(FILE *f);
