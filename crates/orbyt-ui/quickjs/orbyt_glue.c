/*
 * OrbytOS ↔ QuickJS glue.
 *
 * Every function crossing into Rust takes and returns only integers and
 * pointers: the kernel's Rust code is built soft-float (no SSE), while
 * QuickJS is built with SSE2, so doubles never cross the boundary by value
 * (numbers travel as their IEEE-754 bits in a uint64_t).
 */
#include <stdint.h>
#include <stddef.h>
#include <string.h>
#include <stdlib.h>
#include "quickjs.h"

/* ── implemented in Rust (crates/orbyt-ui/src/qjs/mod.rs) ── */
extern int orbyt_qjs_interrupt(void);
extern int orbyt_qjs_host(const char *op, size_t oplen, int argc, const char *const *argv,
                          const size_t *lens, const char **out, size_t *out_len);
extern int orbyt_qjs_resolve(const char *base, size_t blen, const char *name, size_t nlen,
                             const char **out, size_t *out_len);
extern int orbyt_qjs_load_module(const char *url, size_t len, const char **out, size_t *out_len);
extern void orbyt_qjs_report(const char *msg, size_t len);

/* result kinds shared with Rust */
#define OQ_UNDEF 0
#define OQ_BOOL 1
#define OQ_NUM 2
#define OQ_STR 3
#define OQ_OBJ 4
#define OQ_NULL 5

typedef struct OqResult {
    int kind;
    uint64_t num; /* bool value or double bits */
    char *str;    /* malloc'ed, NUL-terminated (freed by Rust with free) */
    size_t len;
} OqResult;

static char *oq_dup(const char *s, size_t len)
{
    char *p = malloc(len + 1);
    if (!p)
        return NULL;
    memcpy(p, s, len);
    p[len] = 0;
    return p;
}

static void oq_set_str(OqResult *r, const char *s, size_t len)
{
    r->str = oq_dup(s, len);
    r->len = r->str ? len : 0;
}

static int oq_interrupt(JSRuntime *rt, void *opaque)
{
    (void)rt;
    (void)opaque;
    return orbyt_qjs_interrupt();
}

/* "Name: message" plus the stack trace when there is one. */
static void oq_describe(JSContext *ctx, JSValueConst v, OqResult *r)
{
    size_t len = 0, slen = 0;
    const char *s = JS_ToCStringLen(ctx, &len, v);
    const char *st = NULL;
    JSValue stack = JS_UNDEFINED;
    if (JS_IsObject(v)) {
        stack = JS_GetPropertyStr(ctx, v, "stack");
        if (JS_IsString(stack))
            st = JS_ToCStringLen(ctx, &slen, stack);
    }
    if (!s) {
        JS_FreeValue(ctx, JS_GetException(ctx));
        s = JS_ToCStringLen(ctx, &len, JS_NewString(ctx, "excepción"));
    }
    if (s) {
        size_t total = len + (st ? slen + 1 : 0);
        char *p = malloc(total + 1);
        if (p) {
            memcpy(p, s, len);
            if (st) {
                p[len] = '\n';
                memcpy(p + len + 1, st, slen);
            }
            p[total] = 0;
            r->str = p;
            r->len = total;
        }
        JS_FreeCString(ctx, s);
    }
    if (st)
        JS_FreeCString(ctx, st);
    JS_FreeValue(ctx, stack);
}

static void oq_report_value(JSContext *ctx, const char *prefix, JSValueConst v)
{
    OqResult r = { 0 };
    oq_describe(ctx, v, &r);
    size_t pl = strlen(prefix);
    char *p = malloc(pl + r.len + 1);
    if (p) {
        memcpy(p, prefix, pl);
        if (r.str)
            memcpy(p + pl, r.str, r.len);
        p[pl + r.len] = 0;
        orbyt_qjs_report(p, pl + r.len);
        free(p);
    }
    free(r.str);
}

static void oq_report_exception(JSContext *ctx, const char *prefix)
{
    JSValue e = JS_GetException(ctx);
    oq_report_value(ctx, prefix, e);
    JS_FreeValue(ctx, e);
}

/* __host(op, ...args): the single bridge from JavaScript to the page (JsDomHost). */
static JSValue oq_host(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv)
{
    const char *strs[8];
    size_t lens[8];
    const char *out = NULL;
    size_t out_len = 0;
    int i, n, kind;
    JSValue ret;
    (void)this_val;
    n = argc > 8 ? 8 : argc;
    if (n < 1)
        return JS_UNDEFINED;
    for (i = 0; i < n; i++) {
        if (JS_IsUndefined(argv[i]) || JS_IsNull(argv[i])) {
            strs[i] = NULL;
            lens[i] = 0;
            continue;
        }
        strs[i] = JS_ToCStringLen(ctx, &lens[i], argv[i]);
        if (!strs[i]) {
            while (--i >= 0)
                if (strs[i])
                    JS_FreeCString(ctx, strs[i]);
            return JS_EXCEPTION;
        }
    }
    if (!strs[0]) {
        ret = JS_UNDEFINED;
        goto done;
    }
    kind = orbyt_qjs_host(strs[0], lens[0], n - 1, strs + 1, lens + 1, &out, &out_len);
    switch (kind) {
    case 1: /* JSON (Rust guarantees out[out_len] == 0) */
        ret = JS_ParseJSON(ctx, out, out_len, "<orbyt>");
        break;
    case 2: /* raw string */
        ret = JS_NewStringLen(ctx, out, out_len);
        break;
    case 3: /* error */
        ret = JS_ThrowTypeError(ctx, "%.*s", (int)out_len, out);
        break;
    default:
        ret = JS_UNDEFINED;
        break;
    }
done:
    for (i = 0; i < n; i++)
        if (strs[i])
            JS_FreeCString(ctx, strs[i]);
    return ret;
}

/* ── ES modules: specifiers are resolved and fetched by the page ── */
static char *oq_normalize(JSContext *ctx, const char *base, const char *name, void *opaque)
{
    const char *out = NULL;
    size_t len = 0;
    char *p;
    (void)opaque;
    if (!orbyt_qjs_resolve(base, strlen(base), name, strlen(name), &out, &len)) {
        JS_ThrowReferenceError(ctx, "no se puede resolver el módulo '%s'", name);
        return NULL;
    }
    p = js_malloc(ctx, len + 1);
    if (!p)
        return NULL;
    memcpy(p, out, len);
    p[len] = 0;
    return p;
}

/* import.meta.url = the module's URL */
static void oq_set_meta(JSContext *ctx, JSModuleDef *m, const char *url)
{
    JSValue meta = JS_GetImportMeta(ctx, m);
    if (JS_IsObject(meta)) {
        JS_SetPropertyStr(ctx, meta, "url", JS_NewString(ctx, url));
        JS_SetPropertyStr(ctx, meta, "main", JS_FALSE);
    }
    JS_FreeValue(ctx, meta);
}

static JSModuleDef *oq_loader(JSContext *ctx, const char *name, void *opaque)
{
    const char *src = NULL;
    size_t len = 0;
    char *buf;
    JSValue fn;
    JSModuleDef *m;
    (void)opaque;
    if (!orbyt_qjs_load_module(name, strlen(name), &src, &len)) {
        JS_ThrowReferenceError(ctx, "no se pudo cargar el módulo '%s'", name);
        return NULL;
    }
    buf = oq_dup(src, len); /* JS_Eval needs a NUL-terminated copy */
    if (!buf) {
        JS_ThrowOutOfMemory(ctx);
        return NULL;
    }
    fn = JS_Eval(ctx, buf, len, name, JS_EVAL_TYPE_MODULE | JS_EVAL_FLAG_COMPILE_ONLY);
    free(buf);
    if (JS_IsException(fn))
        return NULL;
    m = JS_VALUE_GET_PTR(fn);
    oq_set_meta(ctx, m, name);
    JS_FreeValue(ctx, fn);
    return m;
}

static void oq_rejection(JSContext *ctx, JSValueConst promise, JSValueConst reason,
                         JS_BOOL is_handled, void *opaque)
{
    (void)promise;
    (void)opaque;
    if (!is_handled)
        oq_report_value(ctx, "Uncaught (in promise) ", reason);
}

/* ── API used by Rust ── */

void *oq_new(size_t mem_limit, size_t max_stack)
{
    JSRuntime *rt = JS_NewRuntime();
    JSContext *ctx;
    JSValue g;
    if (!rt)
        return NULL;
    JS_SetMemoryLimit(rt, mem_limit);
    JS_SetMaxStackSize(rt, max_stack);
    JS_SetGCThreshold(rt, 8 << 20);
    JS_SetInterruptHandler(rt, oq_interrupt, NULL);
    JS_SetModuleLoaderFunc(rt, oq_normalize, oq_loader, NULL);
    JS_SetHostPromiseRejectionTracker(rt, oq_rejection, NULL);
    ctx = JS_NewContext(rt);
    if (!ctx) {
        JS_FreeRuntime(rt);
        return NULL;
    }
    g = JS_GetGlobalObject(ctx);
    JS_SetPropertyStr(ctx, g, "__host", JS_NewCFunction(ctx, oq_host, "__host", 1));
    JS_FreeValue(ctx, g);
    return ctx;
}

void oq_free(void *c)
{
    JSContext *ctx = c;
    JSRuntime *rt;
    if (!ctx)
        return;
    rt = JS_GetRuntime(ctx);
    JS_FreeContext(ctx);
    JS_FreeRuntime(rt);
}

/* Must be called right after switching to the JS stack. */
void oq_enter(void *c)
{
    JS_UpdateStackTop(JS_GetRuntime((JSContext *)c));
}

static void oq_set_value(JSContext *ctx, JSValueConst v, OqResult *r)
{
    size_t len;
    const char *s;
    if (JS_IsUndefined(v)) {
        r->kind = OQ_UNDEF;
    } else if (JS_IsNull(v)) {
        r->kind = OQ_NULL;
    } else if (JS_IsBool(v)) {
        r->kind = OQ_BOOL;
        r->num = JS_ToBool(ctx, v);
    } else if (JS_IsNumber(v)) {
        double d = 0;
        JS_ToFloat64(ctx, &d, v);
        r->kind = OQ_NUM;
        memcpy(&r->num, &d, 8);
    } else {
        r->kind = JS_IsString(v) ? OQ_STR : OQ_OBJ;
        s = JS_ToCStringLen(ctx, &len, v);
        if (s) {
            oq_set_str(r, s, len);
            JS_FreeCString(ctx, s);
        } else {
            JS_FreeValue(ctx, JS_GetException(ctx));
            oq_set_str(r, "[object]", 8);
        }
    }
}

/* Runs queued promise jobs; returns how many ran. */
int oq_run_jobs(void *c)
{
    JSContext *ctx = c, *jc;
    JSRuntime *rt = JS_GetRuntime(ctx);
    int n = 0, ret;
    while (n < 100000) {
        ret = JS_ExecutePendingJob(rt, &jc);
        if (ret == 0)
            break;
        if (ret < 0) {
            oq_report_exception(jc, "[QuickJS] ");
            if (orbyt_qjs_interrupt())
                break;
        }
        n++;
    }
    return n;
}

/* Settles a finished value: an exception is described, anything else converted. */
static int oq_finish(JSContext *ctx, JSValue v, OqResult *r)
{
    if (JS_IsException(v)) {
        JSValue e = JS_GetException(ctx);
        oq_describe(ctx, e, r);
        JS_FreeValue(ctx, e);
        return 1;
    }
    oq_set_value(ctx, v, r);
    JS_FreeValue(ctx, v);
    return 0;
}

/* Evaluates NUL-terminated `code`. Returns 0 on success, 1 when an exception was thrown. */
int oq_eval(void *c, const char *code, size_t len, const char *fname, int is_module, OqResult *r)
{
    JSContext *ctx = c;
    JSValue v;
    memset(r, 0, sizeof(*r));
    if (is_module) {
        v = JS_Eval(ctx, code, len, fname, JS_EVAL_TYPE_MODULE | JS_EVAL_FLAG_COMPILE_ONLY);
        if (JS_IsException(v))
            return oq_finish(ctx, v, r);
        oq_set_meta(ctx, JS_VALUE_GET_PTR(v), fname);
        v = JS_EvalFunction(ctx, v);
        if (JS_IsException(v))
            return oq_finish(ctx, v, r);
        oq_run_jobs(ctx);
        /* module evaluation returns a promise */
        if (JS_IsObject(v) && JS_PromiseState(ctx, v) == JS_PROMISE_REJECTED) {
            JSValue e = JS_PromiseResult(ctx, v);
            oq_describe(ctx, e, r);
            JS_FreeValue(ctx, e);
            JS_FreeValue(ctx, v);
            return 1;
        }
        JS_FreeValue(ctx, v);
        return 0;
    }
    v = JS_Eval(ctx, code, len, fname, JS_EVAL_TYPE_GLOBAL);
    return oq_finish(ctx, v, r);
}

/* Calls globalThis.__orbyt[name](...JSON.parse(args)). */
int oq_call(void *c, const char *name, const char *args, size_t args_len, OqResult *r)
{
    JSContext *ctx = c;
    JSValue g, o, f, a, v;
    JSValue argv[8];
    int64_t n = 0;
    int i;
    memset(r, 0, sizeof(*r));
    g = JS_GetGlobalObject(ctx);
    o = JS_GetPropertyStr(ctx, g, "__orbyt");
    JS_FreeValue(ctx, g);
    f = JS_GetPropertyStr(ctx, o, name);
    if (!JS_IsFunction(ctx, f)) {
        JS_FreeValue(ctx, f);
        JS_FreeValue(ctx, o);
        r->kind = OQ_UNDEF;
        return 0;
    }
    a = JS_ParseJSON(ctx, args, args_len, "<args>");
    if (JS_IsException(a)) {
        JS_FreeValue(ctx, f);
        JS_FreeValue(ctx, o);
        return oq_finish(ctx, a, r);
    }
    {
        JSValue l = JS_GetPropertyStr(ctx, a, "length");
        JS_ToInt64(ctx, &n, l);
        JS_FreeValue(ctx, l);
    }
    if (n > 8)
        n = 8;
    for (i = 0; i < n; i++)
        argv[i] = JS_GetPropertyUint32(ctx, a, i);
    v = JS_Call(ctx, f, o, (int)n, argv);
    for (i = 0; i < n; i++)
        JS_FreeValue(ctx, argv[i]);
    JS_FreeValue(ctx, a);
    JS_FreeValue(ctx, f);
    JS_FreeValue(ctx, o);
    return oq_finish(ctx, v, r);
}
