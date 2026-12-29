import re
T='tree/crates/'
def sub(p,pairs):
    s=open(T+p,encoding='utf-8').read()
    for a,b in pairs:
        assert s.count(a)==1,(p,a[:60],s.count(a)); s=s.replace(a,b)
    open(T+p,'w',encoding='utf-8',newline='\n').write(s)
sub('orbyt-gfx/src/icon_data.rs',[('pub static ICON_RIONAI_128','pub static RION_LOGO_96: &[u8] = include_bytes!("../assets/rionlogo_96.rgba");\npub static RION_LOGO_20: &[u8] = include_bytes!("../assets/rionlogo_20.rgba");\npub static RION_LOGO_28: &[u8] = include_bytes!("../assets/rionlogo_28.rgba");\npub static RION_LOGO_14: &[u8] = include_bytes!("../assets/rionlogo_14.rgba");\npub static RION_ICON_26: &[u8] = include_bytes!("../assets/rionai_26.rgba");\npub static ICON_RIONAI_128')])
s=open(T+'orbyt-ui/src/apps/rionai.rs',encoding='utf-8').read()
i=s.index('fn draw_star('); j=s.index('#[derive(Clone, Copy)]\nenum Icon')
s=s[:i]+'''fn draw_star(canvas: &mut Canvas, cx: i32, cy: i32, r: i32, alpha: u8) {
    use orbyt_gfx::icon_data as d;
    if r <= 0 { return; }
    let (src, n) = if r >= 24 { (d::RION_LOGO_96, 96) } else if r > 11 { (d::RION_LOGO_28, 28) } else { (d::RION_LOGO_20, 20) };
    let size = if r >= 24 { 76 } else if r > 11 { 28 } else { 20 };
    if size == n && alpha == 255 { canvas.blit_rgba(cx - size / 2, cy - size / 2, size, size, src); }
    else { canvas.blit_rgba_smooth(cx - size / 2, cy - size / 2, size, size, n, n, src, alpha); }
}

'''+s[j:]
s=s.replace('stroke_rounded_rect,\n};','stroke_rounded_rect,\n};',1).replace('fill_rounded_rect, isqrt_u64, stroke','fill_rounded_rect, stroke')
open(T+'orbyt-ui/src/apps/rionai.rs','w',encoding='utf-8',newline='\n').write(s)
s=open(T+'orbyt-ui/src/rion.rs',encoding='utf-8').read()
i=s.index('        let (top_c, bot_c, rim_c) = if self.open || hov'); j=s.index('        if self.open || hov || busy {')
s=s[:i]+'''        let (top_c, bot_c, rim_c) = if self.open || hov {
            (Color::rgb(58, 58, 74), Color::rgb(24, 24, 32), Color::rgba(150, 140, 255, 200))
        } else {
            (Color::rgb(44, 44, 54), Color::rgb(14, 14, 19), Color::rgba(150, 140, 255, 120))
        };

'''+s[j:]
s=s.replace('draw_ai_sparkle(canvas, b.x + 14, b.y + 10, busy);','canvas.blit_rgba(b.x + 8, b.y + 3, 14, 14, orbyt_gfx::icon_data::RION_LOGO_14);')
i=s.index('        fill_circle_aa(canvas, r.x + 24, hy + 20, 13,'); j=s.index('        draw_text(canvas, r.x + 44, hy + 6, "RionAI"')
s=s[:i]+'        canvas.blit_rgba(r.x + 11, hy + 7, 26, 26, orbyt_gfx::icon_data::RION_ICON_26);\n'+s[j:]
i=s.index('fn draw_ai_sparkle('); j=s.index('/// Greedy word wrap; very long')
s=s[:i]+s[j:]
s=s.replace('pub fn is_linked() -> bool {\n    is_valid','pub fn is_linked() -> bool {\n    #[cfg(target_arch = "wasm32")]\n    return true;\n    #[cfg(not(target_arch = "wasm32"))]\n    is_valid')
open(T+'orbyt-ui/src/rion.rs','w',encoding='utf-8',newline='\n').write(s)
s=open(T+'orbyt-ui/src/aero.rs',encoding='utf-8').read()
def rep(a,b):
    global s
    assert s.count(a)==1,(a,s.count(a)); s=s.replace(a,b)
rep("pub fn unsupported() -> Option<&'static str> {","pub fn unsupported() -> Option<&'static str> {\n    if cfg!(target_arch = \"wasm32\") { return None; }")
rep("pub fn unsupported_model(model: usize) -> Option<String> {","pub fn unsupported_model(model: usize) -> Option<String> {\n    if cfg!(target_arch = \"wasm32\") { return None; }")
rep("pub fn status_of(model: usize) -> Status {","pub fn status_of(model: usize) -> Status {\n    if cfg!(target_arch = \"wasm32\") {\n        return Status { stage: if model == AERO { Stage::Ready } else { Stage::Absent }, done: 0, speed: 0, error: String::new() };\n    }")
rep("pub fn enabled() -> bool {","pub fn enabled() -> bool {\n    if cfg!(target_arch = \"wasm32\") { return true; }")
i=s.index("    let r = (|| {\n        if g.as_ref().is_some_and(|e| e.model != model)")
s=s[:i]+'''    #[cfg(target_arch = "wasm32")]
    {
        let r = replay(turns.last().map_or("", |t| t.text));
        ANSWERING.store(false, Ordering::Release);
        PARTIAL.lock().clear();
        drop(g);
        changed();
        return r;
    }
    #[cfg(not(target_arch = "wasm32"))]
'''+s[i:]
s+='''
/// Film build: plays back an answer Aero really gave (recorded with this same engine).
#[cfg(target_arch = "wasm32")]
fn replay(q: &str) -> Result<String, String> {
    #[link(wasm_import_module = "orbyt")]
    extern "C" {
        fn demo_answer(q: *const u8, qn: u32, out: *mut u8, max: u32) -> u32;
        fn demo_wait(ms: u32) -> u32;
    }
    let mut buf = alloc::vec![0u8; 65536];
    let n = unsafe { demo_answer(q.as_ptr(), q.len() as u32, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    // Records: ms (u32), length (u32), text.
    let (mut at, mut said, mut last) = (0, String::new(), 0);
    let t0 = timer::uptime_ms();
    while at + 8 <= n && !CANCEL.load(Ordering::Acquire) {
        let ms = u32::from_le_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]) as u64;
        let len = u32::from_le_bytes([buf[at + 4], buf[at + 5], buf[at + 6], buf[at + 7]]) as usize;
        while timer::uptime_ms() < t0 + ms {
            unsafe { demo_wait(2) };
        }
        said.push_str(&String::from_utf8_lossy(&buf[at + 8..at + 8 + len]));
        at += 8 + len;
        *PARTIAL.lock() = said.clone();
        last = ms;
        changed();
    }
    let _ = last;
    Ok(said)
}
'''
open(T+'orbyt-ui/src/aero.rs','w',encoding='utf-8',newline='\n').write(s)
sub('orbyt-ui/src/lib.rs',[('        wm.focus_or_open(AppId::Notes, &ctx);\n        wm.focus_or_open(AppId::Settings, &ctx);\n        if mode.ends_with("-ai")','        if mode.ends_with("-ai")')])
