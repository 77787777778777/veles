## MIT License (at_mcp — behavioural reference, ported in substance)

Used by: veles-atproto (crates/veles-atproto/src/oauth.rs, spaces.rs,
groups.rs, delve_services.rs), veles-atproto-cmd (crates/veles-atproto-cmd/
src/delve.rs). Not a linked crate: at_mcp (github.com/GroveResearch/at_mcp,
commit 52e96f5) is the behavioural reference for the Delvetown Spaces
support (PLAN-delve-town.md T7, decision D3). Ported in substance: the
OAuth loopback-client shape and browser begin/finish consent, the RFC 9449
DPoP proof shape, the agent scope set, the space URI form, the group
join/confirm flow and the org.atgrp.confirmation record shape. Its code is
never run here.

```text
MIT License

Copyright (c) 2026 deepfates

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the &quot;Software&quot;), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED &quot;AS IS&quot;, WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.

```
