//! The user-agent stylesheet: the defaults Chrome applies to HTML elements.

/// Extra rules for documents without a doctype (quirks mode).
pub const QUIRKS_CSS: &str = "table { text-align: start; white-space: normal; line-height: normal; font-weight: normal; font-style: normal; font-size: medium; } img { vertical-align: baseline; }";

pub const UA_CSS: &str = r#"
html, address, blockquote, body, center, dialog, div, figure, figcaption, footer, form, header, hr,
legend, listing, main, p, plaintext, pre, search, xmp, article, aside, h1, h2, h3, h4, h5, h6,
hgroup, nav, section, dir, dd, dl, dt, menu, ol, ul, fieldset, details, summary, optgroup { display: block; }
head, link, meta, script, style, title, base, template, noscript, datalist, param, area, noembed, noframes, [hidden], dialog:not([open]) { display: none; }
body { margin: 8px; }
p, blockquote, figure, dl { margin-top: 1em; margin-bottom: 1em; }
blockquote, figure { margin-left: 40px; margin-right: 40px; }
address, i, cite, em, var, dfn { font-style: italic; }
h1 { font-size: 2em; margin-top: 0.67em; margin-bottom: 0.67em; font-weight: bold; }
h2 { font-size: 1.5em; margin-top: 0.83em; margin-bottom: 0.83em; font-weight: bold; }
h3 { font-size: 1.17em; margin-top: 1em; margin-bottom: 1em; font-weight: bold; }
h4 { margin-top: 1.33em; margin-bottom: 1.33em; font-weight: bold; }
h5 { font-size: 0.83em; margin-top: 1.67em; margin-bottom: 1.67em; font-weight: bold; }
h6 { font-size: 0.67em; margin-top: 2.33em; margin-bottom: 2.33em; font-weight: bold; }
article h1, aside h1, nav h1, section h1 { font-size: 1.5em; margin-top: 0.83em; margin-bottom: 0.83em; }
ul, menu, dir { list-style-type: disc; margin-top: 1em; margin-bottom: 1em; padding-left: 40px; }
ol { list-style-type: decimal; margin-top: 1em; margin-bottom: 1em; padding-left: 40px; }
li { display: list-item; }
ul ul, ol ul, ul ol, ol ol, menu ul, ul menu { margin-top: 0; margin-bottom: 0; }
ol ul, ul ul, menu ul, ol menu { list-style-type: circle; }
ol ol ul, ol ul ul, ul ol ul, ul ul ul { list-style-type: square; }
dd { margin-left: 40px; }
hr { color: gray; border-style: inset; border-width: 1px; margin: 0.5em auto; overflow: hidden; }
pre, xmp, plaintext, listing { font-family: monospace; white-space: pre; margin-top: 1em; margin-bottom: 1em; }
code, kbd, samp, tt, tt, var { font-family: monospace; }
pre, code, kbd, samp, tt { font-size: 13px; }
pre code { font-size: inherit; }
b, strong { font-weight: bolder; }
small { font-size: smaller; }
big { font-size: larger; }
sub { vertical-align: sub; font-size: smaller; }
sup { vertical-align: super; font-size: smaller; }
u, ins { text-decoration: underline; }
s, strike, del { text-decoration: line-through; }
mark { background-color: yellow; color: black; }
center { text-align: -webkit-center; }
a:link, a:any-link { color: #0000ee; text-decoration: underline; cursor: pointer; }
q::before { content: "\201C"; }
q::after { content: "\201D"; }
table { display: table; border-collapse: separate; border-spacing: 2px; border-color: gray; box-sizing: border-box; text-indent: 0; }
caption { display: table-caption; text-align: center; }
thead { display: table-header-group; vertical-align: middle; }
tbody { display: table-row-group; vertical-align: middle; }
tfoot { display: table-footer-group; vertical-align: middle; }
col { display: table-column; }
colgroup { display: table-column; }
tr { display: table-row; vertical-align: inherit; }
td, th { display: table-cell; vertical-align: inherit; padding: 1px; }
th { font-weight: bold; text-align: -internal-center; }
img { overflow: clip; }
video, canvas, iframe, embed, object, img, svg, picture { display: inline-block; }
picture { display: inline; }
iframe { border: 2px inset #767676; }
fieldset { margin-left: 2px; margin-right: 2px; padding: 0.35em 0.75em 0.625em; border: 2px groove #c0c0c0; }
legend { padding-left: 2px; padding-right: 2px; }
input, textarea, select, button { margin: 0; font: 13.333px Arial; color: black; letter-spacing: normal; word-spacing: normal; text-transform: none; text-indent: 0; text-shadow: none; display: inline-block; text-align: start; }
input { padding: 1px 2px; border: 2px inset #767676; background-color: white; }
textarea { padding: 2px; border: 1px solid #767676; background-color: white; font-family: monospace; white-space: pre-wrap; }
select { border: 1px solid #767676; border-radius: 2px; background-color: white; padding: 1px 0; }
button, input[type="submit"], input[type="button"], input[type="reset"] { padding: 1px 6px; border: 2px outset #767676; background-color: #efefef; text-align: center; border-radius: 2px; }
input[type="checkbox"], input[type="radio"] { margin: 3px 3px 3px 4px; padding: 0; border: 1px solid #767676; }
input[type="hidden"] { display: none; }
input[type="range"] { border: 0; padding: 0; margin: 2px; background-color: transparent; }
input[type="file"] { border: 0; padding: 0; background-color: transparent; }
input[type="color"] { border: 1px solid #767676; border-radius: 2px; padding: 1px 2px; background-color: #efefef; }
progress, meter { vertical-align: -0.2em; }
audio:not([controls]) { display: none; }
input[type="image"] { border: 0; }
option { display: block; }
summary { display: block; }
details > :not(summary) { display: none; }
details[open] > :not(summary) { display: block; }
abbr[title], acronym[title] { text-decoration: underline; }
ruby { display: inline; }
rt { display: none; }
slot { display: contents; }
dialog[open] { position: absolute; left: 0; right: 0; margin: auto; border: solid; padding: 1em; background-color: white; color: black; width: fit-content; }
svg:not(:root) { overflow: hidden; }
marquee { display: inline-block; width: -webkit-fill-available; }
meter, progress { display: inline-block; width: 160px; height: 16px; }
"#;
