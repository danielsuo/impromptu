//! `<imp-feedback-modal>` modularization, keyboard submit/undo, immediate dismiss+toast, and smooth open CDP tests.

use crate::common::*;
use std::os::unix::fs::PermissionsExt;

#[tokio::test]
async fn feedback_modal_modular_keyboard_undo_dismiss_toast_and_smooth_open_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let cap_out = dir.path().join("captured.json");
    let cap_script = dir.path().join("capture.py");
    std::fs::write(
        &cap_script,
        format!(
            r#"#!/usr/bin/env python3
import json, sys
raw = sys.stdin.read()
with open({:?}, "a") as f:
    f.write(raw.strip() + "\n")
print(json.dumps({{"ok": True, "posted": True}}))
"#,
            cap_out.to_string_lossy()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&cap_script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cfg_p = dir.path().join("config.toml");
    std::fs::write(
        &cfg_p,
        format!(
            "[ui]\ndeveloper_mode = true\n[ui.feedback]\nscript = {:?}\n",
            cap_script.to_string_lossy()
        ),
    )
    .unwrap();

    let u = Ui::start_cfg("feedback_modal_cdp.db", move |c| c.with_config_path(&cfg_p)).await;

    let m1 = u.http("GET", "/components/feedback_modal.js", &[], None).await;
    assert_eq!(m1.status, 200, "feedback_modal.js HTTP status: {}", m1.status);
    assert!(m1.body().contains("ImpFeedbackModal"));
    assert!(m1.body().contains("feedback-modal"));
    let m2 = u.http("GET", "/components/feedback_canvas.js", &[], None).await;
    assert_eq!(m2.status, 200, "feedback_canvas.js HTTP status: {}", m2.status);

    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1280,860", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "chrome did not expose DevTools URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        target = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(target, max_size=16 * 1024 * 1024) as ws:
                seq = 0
                errs = []
                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    cid = seq
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 1280, "height": 860, "deviceScaleFactor": 2, "mobile": False
                })
                await call("Runtime.evaluate", {"expression": "window.__preReload = true; localStorage.clear();"})
                await call("Page.reload", {"ignoreCache": True})

                # Wait for <imp-feedback-fab> + <imp-feedback-modal> and confirm zero topbar [data-feedback-btn] on reloaded page.
                r = None
                for _ in range(60):
                    try:
                        r = await call("Runtime.evaluate", {
                            "expression": """(() => {
                              if (window.__preReload) return false;
                              const host = document.querySelector('[data-feedback-host="1"]');
                              const fabCount = document.querySelectorAll('[data-fb-fab="1"], .imp-fb-fab.is-floating').length;
                              const hdrBtn = document.querySelector('header [data-feedback-btn="1"]');
                              const modalEl = host?.querySelector('imp-feedback-modal');
                              const c = window.IMP_COMPONENTS;
                              return Boolean(
                                fabCount === 0 && hdrBtn && modalEl && c?.ImpFeedbackModal && c?.createFeedbackModal &&
                                c?.mountFeedbackComposer && window.TMUX_WIDGETS?.['feedback-modal'] &&
                                window.IMP_FEEDBACK &&
                                (hdrBtn.textContent || '').includes('Feedback')
                              );
                            })()""",
                            "returnByValue": True,
                        })
                    except AssertionError as exc:
                        if "-32000" not in str(exc):
                            raise
                        r = None
                    if r and r.get("result", {}).get("value"):
                        break
                    await asyncio.sleep(0.1)
                assert r and r["result"]["value"], "modular feedback components did not mount"

                # Install toast spy.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                      window.__fbToasts = [];
                      const origToast = window.IMP.toast.bind(window.IMP);
                      window.IMP.toast = (text, level, dur) => {
                        window.__fbToasts.push({ text, level });
                        return origToast(text, level, dur);
                      };
                    })()""",
                })

                # 1. Click top-right Feedback button and sample sheet rect immediately (during capture) AND after shot decodes.
                fab_rect = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const b = document.querySelector('header [data-feedback-btn="1"]').getBoundingClientRect();
                      return { x: b.left + b.width / 2, y: b.top + b.height / 2 };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": fab_rect["x"], "y": fab_rect["y"], "button": "left", "clickCount": 1})
                await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": fab_rect["x"], "y": fab_rect["y"], "button": "left", "clickCount": 1})

                early = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const veil = document.querySelector('[data-fb-modal="1"]');
                      const sheet = veil.querySelector('.w-fb-sheet');
                      const toggle = veil.querySelector('[data-fb-shot-toggle="1"]');
                      const r = sheet.getBoundingClientRect();
                      return {
                        isOpenClass: veil.classList.contains('is-open'),
                        visibility: getComputedStyle(veil).visibility,
                        top: r.top,
                        height: r.height,
                        offsetTop: sheet.offsetTop,
                        offsetHeight: sheet.offsetHeight,
                        collapsedByDefault: !veil.querySelector('[data-fb-canvas="1"]') && toggle?.getAttribute('aria-expanded') === 'false',
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert early["isOpenClass"] and early["visibility"] != "hidden", early
                assert early["collapsedByDefault"] is True, early

                # Wait for silent background auto-capture to finish while staying collapsed!
                settled = None
                for _ in range(40):
                    settled = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                          const capBtn = document.querySelector('[data-fb-capture="1"]');
                          const sheet = document.querySelector('.w-fb-sheet');
                          const toggle = document.querySelector('[data-fb-shot-toggle="1"]');
                          if (!capBtn || capBtn.textContent !== 'Retake Viewport' || !sheet) return null;
                          const chk = document.querySelector('[data-fb-diag="1"]').getBoundingClientRect();
                          const dl = document.querySelector('[data-fb-download="1"]').getBoundingClientRect();
                          const sendBtn = document.querySelector('[data-fb-submit="1"]');
                          const send = sendBtn.getBoundingClientRect();
                          const footer = document.querySelector('.w-fb-footer');
                          const sr = sheet.getBoundingClientRect();
                          const titleInp = document.querySelector('[data-fb-title="1"]');
                          const shotBox = document.querySelector('.w-fb-shot-box');
                          const shotHdr = shotBox?.querySelector('.w-fb-shot-hdr');
                          const shotActions = shotBox?.querySelector('.w-fb-shot-actions');
                          const iconBtns = Array.from(shotActions?.querySelectorAll('button') || []);
                          const diagInp = document.querySelector('[data-fb-diag="1"]');
                          const diagLbl = diagInp?.closest('label');
                          const hdrRect = shotHdr?.getBoundingClientRect();
                          const toggleRect = toggle?.getBoundingClientRect();
                          return {
                            offsetTop: sheet.offsetTop,
                            offsetHeight: sheet.offsetHeight,
                            hasCanvas: Boolean(document.querySelector('[data-fb-canvas="1"]')),
                            expanded: toggle?.getAttribute('aria-expanded'),
                            toggleText: toggle?.textContent || '',
                            enterKeyHint: titleInp?.getAttribute('enterkeyhint'),
                            hasForm: Boolean(titleInp?.form && titleInp.form === document.querySelector('[data-fb-form="1"]')),
                            sendType: sendBtn?.type,
                            sendDisabledEmpty: Boolean(sendBtn?.disabled),
                            shotIconCount: iconBtns.length,
                            shotIconsHaveSvgAndAria: iconBtns.length >= 3 && iconBtns.every((b) => Boolean(b.querySelector('svg')) && Boolean(b.getAttribute('aria-label')) && Boolean(b.getAttribute('title'))),
                            shotIconsMinSizeOk: iconBtns.every((b) => b.offsetWidth >= 32 && b.offsetHeight >= 32),
                            shotIconsSameRow: Boolean(hdrRect && toggleRect && iconBtns.every((b) => { const r = b.getBoundingClientRect(); return Math.abs(r.top + r.height / 2 - (toggleRect.top + toggleRect.height / 2)) <= 6; })),
                            diagForMatches: Boolean(diagInp?.id && diagLbl?.getAttribute('for') === diagInp.id),
                            chkTop: chk.top, dlTop: dl.top, sendTop: send.top,
                            sendRight: send.right, sendBottom: send.bottom,
                            sheetRight: sr.right, sheetBottom: sr.bottom,
                            footerScrollW: footer.scrollWidth, footerClientW: footer.clientWidth,
                          };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if settled:
                        break
                    await asyncio.sleep(0.05)
                assert settled, "auto-capture did not settle"
                assert settled["hasCanvas"] is False and settled["expanded"] == "false", settled
                assert settled["toggleText"].startswith("▸ Screenshot"), settled
                assert settled["enterKeyHint"] == "send" and settled["hasForm"] and settled["sendType"] == "submit", settled
                assert settled["sendDisabledEmpty"] is True, settled
                assert settled["shotIconsHaveSvgAndAria"] is True, settled
                assert settled["shotIconsMinSizeOk"] is True, settled
                assert settled["shotIconsSameRow"] is True, settled
                assert settled["diagForMatches"] is True, settled
                assert abs(settled["chkTop"] - settled["sendTop"]) < 16, settled
                assert abs(settled["dlTop"] - settled["sendTop"]) < 16, settled
                assert settled["sendRight"] <= settled["sheetRight"] + 1 and settled["sendBottom"] <= settled["sheetBottom"] + 1, settled
                assert settled["footerScrollW"] <= settled["footerClientW"] + 1, settled
                # Zero layout jump between opening frame and decoded silent screenshot!
                assert abs(early["offsetTop"] - settled["offsetTop"]) <= 2, (early, settled)
                assert abs(early["offsetHeight"] - settled["offsetHeight"]) <= 2, (early, settled)

                # Expand screenshot by clicking toggle -> canvas mounts cleanly.
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]').click()"})
                r_cv = None
                for _ in range(30):
                    r_cv = await call("Runtime.evaluate", {
                        "expression": """(() => {
                          const c = document.querySelector('[data-fb-canvas="1"]');
                          if (!c || c.width <= 100) return null;
                          const cr = c.getBoundingClientRect();
                          return { cx: cr.left, cy: cr.top, cw: cr.width, ch: cr.height };
                        })()""",
                        "returnByValue": True,
                    })
                    if r_cv.get("result", {}).get("value"):
                        break
                    await asyncio.sleep(0.05)
                late = r_cv["result"]["value"]
                assert late, "canvas did not appear after expanding screenshot toggle"

                # 1b. Desktop single-line SVG-icon toolbar check (no Pan/Zoom).
                desk_tb = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const tb = document.querySelector('.w-fb-toolbar');
                      const btns = Array.from(tb.querySelectorAll('button'));
                      const tops = btns.map(b => b.getBoundingClientRect().top);
                      return {
                        noHand: !document.querySelector('[data-fb-tool="hand"]'),
                        noZoomIn: !document.querySelector('[data-fb-zoom-in]'),
                        noZoomOut: !document.querySelector('[data-fb-zoom-out]'),
                        noZoomLbl: !document.querySelector('[data-fb-zoom-label]'),
                        hasArrow: Boolean(document.querySelector('[data-fb-tool="arrow"] svg')),
                        hasBox: Boolean(document.querySelector('[data-fb-tool="box"] svg')),
                        hasPen: Boolean(document.querySelector('[data-fb-tool="pen"] svg')),
                        hasRedact: Boolean(document.querySelector('[data-fb-tool="redact"] svg')),
                        hasColor: Boolean(document.querySelector('[data-fb-action="color"] svg')),
                        hasUndo: Boolean(document.querySelector('[data-fb-undo="1"] svg')),
                        hasClear: Boolean(document.querySelector('[data-fb-clear-ops="1"] svg')),
                        allSvgTooltips: btns.every(b => Boolean(b.querySelector('svg')) && Boolean(b.title) && Boolean(b.getAttribute('aria-label')) && b.textContent.trim() === ''),
                        rowSpread: Math.max(...tops) - Math.min(...tops),
                        scrollW: tb.scrollWidth,
                        clientW: tb.clientWidth,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert desk_tb["noHand"] and desk_tb["noZoomIn"] and desk_tb["noZoomOut"] and desk_tb["noZoomLbl"], desk_tb
                assert desk_tb["hasArrow"] and desk_tb["hasBox"] and desk_tb["hasPen"] and desk_tb["hasRedact"] and desk_tb["hasColor"] and desk_tb["hasUndo"] and desk_tb["hasClear"], desk_tb
                assert desk_tb["allSvgTooltips"] is True, desk_tb
                assert desk_tb["rowSpread"] <= 4 and desk_tb["scrollW"] <= desk_tb["clientW"] + 1, desk_tb

                # 2. Type in Summary, then draw 2 boxes on canvas, verify canvas took focus & Cmd/Ctrl+Z undoes marks!
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const inp = document.querySelector('[data-fb-title="1"]');
                      inp.focus();
                      inp.value = 'Canvas undo title';
                      inp.dispatchEvent(new Event('input', { bubbles: true }));
                    })()""",
                })

                async def draw_box(x0, y0, x1, y1):
                    await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": x0, "y": y0})
                    await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": x0, "y": y0, "button": "left", "clickCount": 1})
                    await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": x1, "y": y1, "buttons": 1})
                    await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": x1, "y": y1, "button": "left", "clickCount": 1})

                await draw_box(late["cx"] + 30, late["cy"] + 30, late["cx"] + 110, late["cy"] + 90)
                await draw_box(late["cx"] + 130, late["cy"] + 40, late["cx"] + 210, late["cy"] + 100)

                after_draw = (await call("Runtime.evaluate", {
                    "expression": """(() => ({
                      marks: document.querySelector('[data-fb-shot-toggle="1"]').textContent,
                      isCanvasActive: document.activeElement?.getAttribute('data-fb-canvas') === '1',
                      titleVal: document.querySelector('[data-fb-title="1"]').value,
                    }))()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert "2 marks" in after_draw["marks"], after_draw
                assert after_draw["isCanvasActive"], after_draw

                # Ctrl+Z undoes box 2 -> 1 mark; Meta+Z undoes box 1 -> 0 marks; Summary text stays intact.
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "z", "code": "KeyZ", "modifiers": 2})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "z", "code": "KeyZ", "modifiers": 2})
                m1_txt = (await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]').textContent",
                    "returnByValue": True,
                }))["result"]["value"]
                assert "1 mark" in m1_txt and "1 marks" not in m1_txt, m1_txt

                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "z", "code": "KeyZ", "modifiers": 4})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "z", "code": "KeyZ", "modifiers": 4})
                m0_txt = (await call("Runtime.evaluate", {
                    "expression": "({ marks: document.querySelector('[data-fb-shot-toggle=\"1\"]').textContent, title: document.querySelector('[data-fb-title=\"1\"]').value })",
                    "returnByValue": True,
                }))["result"]["value"]
                assert "0 marks" in m0_txt["marks"] and m0_txt["title"] == "Canvas undo title", m0_txt

                # 3. Enter in Details textarea inserts newline (does NOT submit); Enter in Summary submits + dismisses + toasts!
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-fb-body=\"1\"]').focus()",
                })
                await call("Input.insertText", {"text": "Line1"})
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "text": "\r"})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})
                await call("Input.insertText", {"text": "Line2"})
                after_ta_enter = (await call("Runtime.evaluate", {
                    "expression": "({ open: window.IMP_FEEDBACK.isOpen(), body: document.querySelector('[data-fb-body=\"1\"]').value })",
                    "returnByValue": True,
                }))["result"]["value"]
                assert after_ta_enter["open"] is True and after_ta_enter["body"] == "Line1\nLine2", after_ta_enter

                # Now focus Summary and press Enter -> submits, dismisses modal, shows 'Feedback sent' toast.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-fb-title=\"1\"]').focus()",
                })
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})

                st_after = None
                for _ in range(35):
                    st_after = (await call("Runtime.evaluate", {
                        "expression": "({ open: window.IMP_FEEDBACK.isOpen(), toasts: window.__fbToasts })",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if st_after["open"] is False and any("Feedback sent" in t["text"] for t in st_after["toasts"]):
                        break
                    await asyncio.sleep(0.05)
                assert st_after["open"] is False, st_after
                assert any("Feedback sent" in t["text"] for t in st_after["toasts"]), st_after

                # 4. Reopen modal -> Summary, Details, banner, marks, AND collapsed screenshot state MUST all be cleanly reset!
                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.open()"})
                await asyncio.sleep(0.25)
                reopened = (await call("Runtime.evaluate", {
                    "expression": """(() => ({
                      open: window.IMP_FEEDBACK.isOpen(),
                      title: document.querySelector('[data-fb-title="1"]').value,
                      body: document.querySelector('[data-fb-body="1"]').value,
                      hasBanner: Boolean(document.querySelector('[data-fb-banner]')),
                      shotText: document.querySelector('[data-fb-shot-toggle="1"]').textContent,
                      expanded: document.querySelector('[data-fb-shot-toggle="1"]').getAttribute('aria-expanded'),
                      hasCanvas: Boolean(document.querySelector('[data-fb-canvas="1"]')),
                    }))()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert reopened["open"] is True and reopened["title"] == "" and reopened["body"] == "", reopened
                assert reopened["hasBanner"] is False, reopened
                assert reopened["expanded"] == "false" and reopened["hasCanvas"] is False, reopened

                # 4b. Mobile soft-keyboard `beforeinput` insertLineBreak on Summary submits cleanly!
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const inp = document.querySelector('[data-fb-title="1"]');
                      inp.focus();
                      inp.value = 'Mobile keyboard beforeinput';
                      inp.dispatchEvent(new Event('input', { bubbles: true }));
                      const bi = new InputEvent('beforeinput', { inputType: 'insertLineBreak', bubbles: true, cancelable: true });
                      window.__fbBeforeInputPrevented = !inp.dispatchEvent(bi);
                    })()""",
                })
                st_bi = None
                for _ in range(35):
                    st_bi = (await call("Runtime.evaluate", {
                        "expression": "({ open: window.IMP_FEEDBACK.isOpen(), prevented: window.__fbBeforeInputPrevented })",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if st_bi["open"] is False:
                        break
                    await asyncio.sleep(0.05)
                assert st_bi["open"] is False and st_bi["prevented"] is True, st_bi

                # 5. Reopen -> Download Bundle immediately dismisses modal, shows toast, and resets on next reopen!
                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.open()"})
                await asyncio.sleep(0.2)
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const inp = document.querySelector('[data-fb-title="1"]');
                      inp.value = 'Bundle draft';
                      inp.dispatchEvent(new Event('input', { bubbles: true }));
                      document.querySelector('[data-fb-download="1"]').click();
                    })()""",
                })
                after_dl = (await call("Runtime.evaluate", {
                    "expression": "({ open: window.IMP_FEEDBACK.isOpen(), toasts: window.__fbToasts })",
                    "returnByValue": True,
                }))["result"]["value"]
                assert after_dl["open"] is False, after_dl
                assert any("bundle" in t["text"].lower() for t in after_dl["toasts"]), after_dl

                # 5b. Mobile 390x844 viewport: collapsed screenshot, single-line footer with visible Send, paste auto-expand & submit.
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True
                })
                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.open()"})
                mob = None
                for _ in range(35):
                    mob = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                          const capBtn = document.querySelector('[data-fb-capture="1"]');
                          const sheet = document.querySelector('.w-fb-sheet');
                          if (!capBtn || capBtn.textContent !== 'Retake Viewport' || !sheet) return null;
                          const sr = sheet.getBoundingClientRect();
                          const chk = document.querySelector('[data-fb-diag="1"]').getBoundingClientRect();
                          const dlBtn = document.querySelector('[data-fb-download="1"]');
                          const sendBtn = document.querySelector('[data-fb-submit="1"]');
                          const dl = dlBtn.getBoundingClientRect();
                          const send = sendBtn.getBoundingClientRect();
                          const footer = document.querySelector('.w-fb-footer');
                          const toggle = document.querySelector('[data-fb-shot-toggle="1"]');
                          return {
                            hasCanvas: Boolean(document.querySelector('[data-fb-canvas="1"]')),
                            expanded: toggle?.getAttribute('aria-expanded'),
                            chkTop: chk.top, dlTop: dl.top, sendTop: send.top,
                            sendW: send.width, sendH: send.height,
                            sendRight: send.right, sendBottom: send.bottom,
                            sheetRight: sr.right, sheetBottom: sr.bottom,
                            footerScrollW: footer.scrollWidth, footerClientW: footer.clientWidth,
                            docOverflow: document.documentElement.scrollWidth > window.innerWidth,
                            compactSendText: sendBtn.querySelector('.w-fb-lbl-compact')?.offsetParent !== null ? sendBtn.querySelector('.w-fb-lbl-compact')?.textContent : null,
                            compactDlText: dlBtn.querySelector('.w-fb-lbl-compact')?.offsetParent !== null ? dlBtn.querySelector('.w-fb-lbl-compact')?.textContent : null,
                          };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if mob:
                        break
                    await asyncio.sleep(0.05)
                assert mob, "mobile modal did not settle"
                assert mob["hasCanvas"] is False and mob["expanded"] == "false", mob
                assert abs(mob["chkTop"] - mob["sendTop"]) < 16, mob
                assert abs(mob["dlTop"] - mob["sendTop"]) < 16, mob
                assert mob["sendW"] >= 36 and mob["sendH"] >= 20, mob
                assert mob["sendRight"] <= mob["sheetRight"] + 1 and mob["sendRight"] <= 390, mob
                assert mob["sendBottom"] <= mob["sheetBottom"] + 1 and mob["sendBottom"] <= 844, mob
                assert mob["footerScrollW"] <= mob["footerClientW"] + 1, mob
                assert mob["docOverflow"] is False, mob
                assert mob["compactSendText"] == "Send" and mob["compactDlText"] == "Bundle", mob

                # Dropping/pasting an image on 390x844 auto-expands Screenshot while keeping footer pinned on one line!
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const b64 = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';
                      const bin = atob(b64);
                      const arr = new Uint8Array(bin.length);
                      for (let i = 0; i < bin.length; i++) arr[i] = bin.charCodeAt(i);
                      const file = new File([arr], 'paste.png', { type: 'image/png' });
                      const dt = new DataTransfer();
                      dt.items.add(file);
                      const ev = new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt });
                      document.querySelector('[data-fb-modal="1"] .w-fb-body').dispatchEvent(ev);
                    })()""",
                })
                mob_exp = None
                for _ in range(30):
                    mob_exp = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                          const c = document.querySelector('[data-fb-canvas="1"]');
                          const toggle = document.querySelector('[data-fb-shot-toggle="1"]');
                          const tb = document.querySelector('.w-fb-toolbar');
                          if (!c || !tb || toggle?.getAttribute('aria-expanded') !== 'true') return null;
                          const sr = document.querySelector('.w-fb-sheet').getBoundingClientRect();
                          const chk = document.querySelector('[data-fb-diag="1"]').getBoundingClientRect();
                          const send = document.querySelector('[data-fb-submit="1"]').getBoundingClientRect();
                          const tbBtns = Array.from(tb.querySelectorAll('button'));
                          const tbTops = tbBtns.map(b => b.getBoundingClientRect().top);
                          const tbLastRight = tbBtns[tbBtns.length - 1].getBoundingClientRect().right;
                          const tbRect = tb.getBoundingClientRect();
                          const hdrRow = document.querySelector('.w-header-actions');
                          const hdrBtn = document.querySelector('header [data-feedback-btn="1"]');
                          const fabCount = document.querySelectorAll('[data-fb-fab="1"], .imp-fb-fab.is-floating').length;
                          const settingsBtn = document.querySelector('.w-settings-btn');
                          return {
                            expanded: toggle.getAttribute('aria-expanded'),
                            chkTop: chk.top, sendTop: send.top,
                            sendBottom: send.bottom, sheetBottom: sr.bottom,
                            tbRowSpread: Math.max(...tbTops) - Math.min(...tbTops),
                            tbScrollW: tb.scrollWidth, tbClientW: tb.clientWidth,
                            tbFits: tbLastRight <= tbRect.right + 1,
                            hdrScrollW: hdrRow ? hdrRow.scrollWidth : 0,
                            hdrClientW: hdrRow ? hdrRow.clientWidth : 0,
                            hdrBtnRight: hdrBtn ? hdrBtn.getBoundingClientRect().right : 9999,
                            fabCount,
                            settingsBtnRight: settingsBtn ? settingsBtn.getBoundingClientRect().right : 9999,
                          };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if mob_exp:
                        break
                    await asyncio.sleep(0.05)
                assert mob_exp and mob_exp["expanded"] == "true", mob_exp
                assert abs(mob_exp["chkTop"] - mob_exp["sendTop"]) < 16, mob_exp
                assert mob_exp["sendBottom"] <= mob_exp["sheetBottom"] + 1, mob_exp
                assert mob_exp["tbRowSpread"] <= 4, f"Mobile toolbar wrapped: {mob_exp}"
                assert mob_exp["tbScrollW"] <= mob_exp["tbClientW"] + 1 and mob_exp["tbFits"], mob_exp
                assert mob_exp["hdrScrollW"] <= mob_exp["hdrClientW"] + 1, mob_exp
                assert mob_exp["fabCount"] == 0 and mob_exp["hdrBtnRight"] <= 390 and mob_exp["settingsBtnRight"] <= 390, mob_exp

                # Verify 443x447 mobile topbar does not clip trailing controls and has zero floating pill.
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 443, "height": 447, "deviceScaleFactor": 2, "mobile": True
                })
                await asyncio.sleep(0.1)
                mob_443 = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const hdrRow = document.querySelector('.w-header-actions');
                      const hdrBtn = document.querySelector('header [data-feedback-btn="1"]');
                      const fabCount = document.querySelectorAll('[data-fb-fab="1"], .imp-fb-fab.is-floating').length;
                      const settingsBtn = document.querySelector('.w-settings-btn');
                      return {
                        vw: window.innerWidth,
                        hdrScrollW: hdrRow ? hdrRow.scrollWidth : 0,
                        hdrClientW: hdrRow ? hdrRow.clientWidth : 0,
                        hdrBtnRight: hdrBtn ? hdrBtn.getBoundingClientRect().right : 9999,
                        fabCount,
                        settingsBtnRight: settingsBtn ? settingsBtn.getBoundingClientRect().right : 9999,
                        docOverflow: document.documentElement.scrollWidth > window.innerWidth,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert mob_443["hdrScrollW"] <= mob_443["hdrClientW"] + 1, mob_443
                assert mob_443["fabCount"] == 0 and mob_443["hdrBtnRight"] <= 443 and mob_443["settingsBtnRight"] <= 443, mob_443
                assert mob_443["docOverflow"] is False, mob_443
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True
                })
                await asyncio.sleep(0.1)

                # Click Send on mobile 390x844 -> submits and closes cleanly!
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const inp = document.querySelector('[data-fb-title="1"]');
                      inp.value = 'Mobile 390 footer submit';
                      inp.dispatchEvent(new Event('input', { bubbles: true }));
                      document.querySelector('[data-fb-submit="1"]').click();
                    })()""",
                })
                for _ in range(35):
                    is_open_mob = (await call("Runtime.evaluate", {
                        "expression": "window.IMP_FEEDBACK.isOpen()",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if is_open_mob is False:
                        break
                    await asyncio.sleep(0.05)
                assert is_open_mob is False, "mobile Send button did not submit and close modal"
                mob_fab = (await call("Runtime.evaluate", {
                    "expression": "(() => { const fabCount = document.querySelectorAll('[data-fb-fab=\"1\"], .imp-fb-fab.is-floating').length; const tb = document.querySelector('button[data-action=\"mobile-feedback\"]'); const tbr = tb?.getBoundingClientRect(); return { hdr: document.querySelectorAll('header [data-feedback-btn=\"1\"]').length, fabCount, tbW: tbr?.width ?? 0, tbH: tbr?.height ?? 0, tbR: tbr?.right ?? 9999 }; })()",
                    "returnByValue": True,
                }))["result"]["value"]
                assert mob_fab["hdr"] == 1 and mob_fab["fabCount"] == 0 and mob_fab["tbW"] >= 40 and mob_fab["tbH"] >= 44 and mob_fab["tbR"] <= 390, mob_fab

                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.open()"})
                await asyncio.sleep(0.15)
                reopened2 = (await call("Runtime.evaluate", {
                    "expression": """(() => ({
                      title: document.querySelector('[data-fb-title="1"]').value,
                      hasBanner: Boolean(document.querySelector('[data-fb-banner]')),
                    }))()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert reopened2["title"] == "" and reopened2["hasBanner"] is False, reopened2

                # 6. Verify standalone W['feedback-modal'] docked pane rendering.
                docked_ok = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const host = document.createElement('div');
                      document.body.appendChild(host);
                      window.TMUX_WIDGETS['feedback-modal'](host, { id: 'p-fb', kind: 'feedback-modal', title: 'Feedback', spec: {} }, {});
                      return Boolean(host.querySelector('[data-feedback-pane="1"] [data-fb-title="1"]'));
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert docked_ok is True
                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP feedback-modal test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut captured: Vec<serde_json::Value> = Vec::new();
        for _ in 0..100 {
            if let Ok(raw) = std::fs::read_to_string(&cap_out) {
                captured = raw
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| serde_json::from_str(l).unwrap())
                    .collect();
                if captured.len() >= 3 {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(captured.len(), 3, "expected 3 feedback submissions: {captured:?}");
        assert_eq!(captured[0]["title"], "Canvas undo title");
        assert!(captured[0]["body"].as_str().unwrap_or("").contains('\n'));
        assert_eq!(captured[1]["title"], "Mobile keyboard beforeinput");
        assert_eq!(captured[2]["title"], "Mobile 390 footer submit");
    }

    u.end().await;
}

#[tokio::test]
async fn feedback_modal_non_lossy_submit_with_slow_endpoint_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let cap_out = dir.path().join("slow_captured.json");
    let cap_script = dir.path().join("slow_capture.py");
    std::fs::write(
        &cap_script,
        format!(
            r#"#!/usr/bin/env python3
import json, sys, time
raw = sys.stdin.read()
time.sleep(1.0)
data = json.loads(raw)
if "FAIL" in data.get("title", ""):
    print(json.dumps({{"ok": False, "error": "simulated slow failure"}}))
    sys.exit(1)
with open({:?}, "a") as f:
    f.write(raw.strip() + "\n")
print(json.dumps({{"ok": True, "posted": True}}))
"#,
            cap_out.to_string_lossy()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&cap_script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cfg_p = dir.path().join("config.toml");
    std::fs::write(
        &cfg_p,
        format!(
            "[ui]\ndeveloper_mode = true\n[ui.feedback]\nscript = {:?}\n",
            cap_script.to_string_lossy()
        ),
    )
    .unwrap();

    let u = Ui::start_cfg("feedback_modal_slow_cdp.db", move |c| c.with_config_path(&cfg_p)).await;

    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets

url, cap_out = sys.argv[1], sys.argv[2]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1280,860", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "chrome did not expose DevTools URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        target = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(target, max_size=16 * 1024 * 1024) as ws:
                seq = 0
                errs = []
                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    cid = seq
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Runtime.evaluate", {"expression": "window.__preReload = true; localStorage.clear();"})
                await call("Page.reload", {"ignoreCache": True})

                ready = False
                for _ in range(60):
                    try:
                        ready = (await call("Runtime.evaluate", {
                            "expression": "Boolean(!window.__preReload && document.querySelector('header [data-feedback-btn=\"1\"]') && document.querySelectorAll('[data-fb-fab=\"1\"], .imp-fb-fab.is-floating').length === 0 && window.IMP_FEEDBACK && window.IMP?.toast)",
                            "returnByValue": True,
                        })).get("result", {}).get("value")
                    except AssertionError as exc:
                        if "-32000" not in str(exc):
                            raise
                        ready = False
                    if ready:
                        break
                    await asyncio.sleep(0.1)
                assert ready

                await call("Runtime.evaluate", {
                    "expression": """(() => {
                      window.__fbToasts = [];
                      const orig = window.IMP.toast.bind(window.IMP);
                      window.IMP.toast = (text, level, dur) => {
                        window.__fbToasts.push({ text, level });
                        return orig(text, level, dur);
                      };
                    })()""",
                })

                # 1. Desktop 1280x860: open via top-right Feedback button, enter title & body, click Send ->
                # modal MUST dismiss immediately (0ms, before 1.0s endpoint finishes) and show pending toast!
                await call("Runtime.evaluate", {"expression": "document.querySelector('header [data-feedback-btn=\"1\"]').click()"})
                await asyncio.sleep(0.15)
                immediate = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const inp = document.querySelector('[data-fb-title="1"]');
                      inp.value = 'Slow endpoint instant dismiss';
                      inp.dispatchEvent(new Event('input', { bubbles: true }));
                      const bodyTa = document.querySelector('[data-fb-body="1"]');
                      bodyTa.value = 'Dismiss in 0ms and morph toast';
                      bodyTa.dispatchEvent(new Event('input', { bubbles: true }));
                      document.querySelector('[data-fb-submit="1"]').click();
                      const hdrBtn = document.querySelector('header [data-feedback-btn="1"]');
                      const dom = [...document.querySelectorAll('#floatingLayer [data-widget-kind="toast"] .w-toast-stack imp-toast')].map((el) => ({
                        text: el.textContent,
                        fb: el.dataset.fbToast || '',
                        bg: getComputedStyle(el).backgroundColor,
                      }));
                      return {
                        openImmediately: window.IMP_FEEDBACK.isOpen(),
                        hdrBtnVisible: Boolean(hdrBtn && hdrBtn.getBoundingClientRect().width > 20),
                        toastsImmediately: window.__fbToasts.slice(),
                        domImmediately: dom,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert immediate["openImmediately"] is False, immediate
                assert immediate["hdrBtnVisible"] is True, immediate
                assert any("Sending feedback" in t["text"] for t in immediate["toastsImmediately"]), immediate
                assert len(immediate["domImmediately"]) == 1 and immediate["domImmediately"][0]["fb"] == "pending", immediate
                pending_bg = immediate["domImmediately"][0]["bg"]
                assert not os.path.exists(cap_out), "slow endpoint already finished before immediate check"

                # Wait for POST to settle -> pending toast morphs in-place to green 'Feedback sent' ok toast.
                sent_ok = None
                for _ in range(40):
                    state = (await call("Runtime.evaluate", {
                        "expression": "({open: window.IMP_FEEDBACK.isOpen(), toasts: window.__fbToasts, dom: [...document.querySelectorAll('#floatingLayer [data-widget-kind=\"toast\"] .w-toast-stack imp-toast')].map((el) => ({text: el.textContent, fb: el.dataset.fbToast || '', morphed: el.dataset.fbMorphed || '', bg: getComputedStyle(el).backgroundColor}))})",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if state["open"] is False and any("Feedback sent" in t["text"] and t["level"] == "ok" for t in state["toasts"]) and state["dom"] and state["dom"][0]["fb"] == "ok":
                        sent_ok = state; break
                    await asyncio.sleep(0.1)
                assert sent_ok is not None and len(sent_ok["dom"]) == 1 and sent_ok["dom"][0]["text"] == "Feedback sent" and sent_ok["dom"][0]["morphed"] == "1" and sent_ok["dom"][0]["bg"] != pending_bg, (sent_ok, state)
                ok_bg = sent_ok["dom"][0]["bg"]

                # 2. Mobile 443x447 (post-076776 viewport): submit delayed HTTP failure -> closes at 0ms with pending toast,
                # morphs in-place to red err toast on failure, AND reopening preserves draft + inline error banner + Download Bundle!
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 443, "height": 447, "deviceScaleFactor": 2, "mobile": True
                })
                await asyncio.sleep(0.1)
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const origApi = window.IMP.api.bind(window.IMP);
                      window.IMP.api = async (path, opts) => {
                        if (String(path).startsWith('/api/feedback')) {
                          window.__lastFeedbackTimeoutMs = opts?.timeoutMs ?? null;
                          await new Promise((r) => setTimeout(r, 150));
                          return { ok: false, status: 502, data: { error: 'simulated slow failure' } };
                        }
                        return origApi(path, opts);
                      };
                    })()""",
                })
                await call("Runtime.evaluate", {"expression": "document.querySelector('header [data-feedback-btn=\"1\"]').click()"})
                await asyncio.sleep(0.15)
                fail_imm = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      window.__fbToasts = [];
                      const inp = document.querySelector('[data-fb-title="1"]');
                      inp.value = 'FAIL delayed error';
                      inp.dispatchEvent(new Event('input', { bubbles: true }));
                      const bodyTa = document.querySelector('[data-fb-body="1"]');
                      bodyTa.value = 'Must survive failure';
                      bodyTa.dispatchEvent(new Event('input', { bubbles: true }));
                      document.querySelector('[data-fb-submit="1"]').click();
                      const dom = [...document.querySelectorAll('#floatingLayer [data-widget-kind="toast"] .w-toast-stack imp-toast')].map((el) => ({
                        text: el.textContent,
                        fb: el.dataset.fbToast || '',
                        bg: getComputedStyle(el).backgroundColor,
                      }));
                      return {
                        openImmediately: window.IMP_FEEDBACK.isOpen(),
                        toastsImmediately: window.__fbToasts.slice(),
                        domImmediately: dom,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert fail_imm["openImmediately"] is False, fail_imm
                assert any("Sending feedback" in t["text"] for t in fail_imm["toastsImmediately"]), fail_imm
                assert any(d["fb"] == "pending" for d in fail_imm["domImmediately"]), fail_imm

                fail_ok = None
                for _ in range(40):
                    state = (await call("Runtime.evaluate", {
                        "expression": "({open: window.IMP_FEEDBACK.isOpen(), toasts: window.__fbToasts, dom: [...document.querySelectorAll('#floatingLayer [data-widget-kind=\"toast\"] .w-toast-stack imp-toast')].map((el) => ({text: el.textContent, fb: el.dataset.fbToast || '', morphed: el.dataset.fbMorphed || '', bg: getComputedStyle(el).backgroundColor}))})",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if any("Feedback failed:" in t["text"] and t["level"] == "err" for t in state["toasts"]) and any(d["fb"] == "err" for d in state["dom"]):
                        fail_ok = state; break
                    await asyncio.sleep(0.1)
                err_dom = [d for d in (fail_ok or {}).get("dom", []) if d["fb"] == "err"]
                assert fail_ok is not None and fail_ok["open"] is False and len(err_dom) == 1 and err_dom[0]["morphed"] == "1" and err_dom[0]["bg"] not in (pending_bg, ok_bg), (fail_ok, state)

                # Reopen after failure -> failed draft, inline error banner + Download Bundle, and unlocked Send CTA are preserved!
                await call("Runtime.evaluate", {"expression": "document.querySelector('header [data-feedback-btn=\"1\"]').click()"})
                await asyncio.sleep(0.15)
                recovered = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const banner = document.querySelector('[data-fb-banner="err"]');
                      const btn = document.querySelector('[data-fb-submit="1"]');
                      return {
                        open: window.IMP_FEEDBACK.isOpen(),
                        title: document.querySelector('[data-fb-title="1"]')?.value || '',
                        body: document.querySelector('[data-fb-body="1"]')?.value || '',
                        bannerText: banner?.textContent || '',
                        hasFallbackBtn: Boolean(banner && /Download Bundle/i.test(banner.textContent || '')),
                        submitDisabled: Boolean(btn?.disabled),
                        submitText: btn?.textContent?.trim() || '',
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert recovered["open"] is True, recovered
                assert recovered["title"] == "FAIL delayed error" and recovered["body"] == "Must survive failure", recovered
                assert recovered["hasFallbackBtn"] is True and recovered["submitDisabled"] is False, recovered
                assert "Sending" not in recovered["submitText"], recovered
                timeout_ms = (await call("Runtime.evaluate", {"expression": "window.__lastFeedbackTimeoutMs", "returnByValue": True}))["result"]["value"]
                assert isinstance(timeout_ms, (int, float)) and timeout_ms >= 35000, f"expected feedback timeoutMs >= 35000, got {timeout_ms}"
                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    let cap_s = cap_out.to_string_lossy().to_string();
    if let Some(out) = run_cdp_python_script(py, &[&url, &cap_s]).await {
        assert!(
            out.status.success(),
            "Chrome CDP slow-endpoint non-lossy test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut captured: Vec<serde_json::Value> = Vec::new();
        for _ in 0..100 {
            if let Ok(raw) = std::fs::read_to_string(&cap_out) {
                captured = raw
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| serde_json::from_str(l).unwrap())
                    .collect();
                if !captured.is_empty() {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(captured.len(), 1, "expected 1 successful slow submission: {captured:?}");
        assert_eq!(captured[0]["title"], "Slow endpoint instant dismiss");
    }

    u.end().await;
}

#[tokio::test]
async fn feedback_fab_touch_release_and_no_sticky_hover_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    std::fs::write(&cfg_p, "[ui]\ndeveloper_mode = true\n").unwrap();
    let u = Ui::start_cfg("feedback_touch_cdp.db", move |c| c.with_config_path(&cfg_p)).await;

    let py = r#"
import asyncio, json, re, subprocess, sys, tempfile, time, urllib.request, websockets

def parse_rgb(val):
    import math
    m = re.match(r"rgba?\((\d+),\s*(\d+),\s*(\d+)", val or "")
    if m:
        return tuple(int(x) for x in m.groups())
    if val and val.startswith(("oklab(", "oklch(")):
        inner = val.split("(", 1)[1].split(")", 1)[0]
        parts = [float(x.strip().rstrip("%")) for x in inner.split("/")[0].split()[:3]]
        L = parts[0] / 100.0 if "%" in inner.split()[0] else parts[0]
        a, b = (parts[1] * math.cos(math.radians(parts[2])), parts[1] * math.sin(math.radians(parts[2]))) if val.startswith("oklch(") else (parts[1], parts[2])
        l_, m_, s_ = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3, (L - 0.1055613458 * a - 0.0638541728 * b) ** 3, (L - 0.0894841775 * a - 1.2914855480 * b) ** 3
        f = lambda c: int(round(255 * (1.055 * (max(0.0, min(1.0, c)) ** (1 / 2.4)) - 0.055 if c > 0.0031308 else 12.92 * max(0.0, min(1.0, c)))))
        return (f(+4.0767416621 * l_ - 3.3077115913 * m_ + 0.2309699292 * s_), f(-1.2684380046 * l_ + 2.6097574011 * m_ - 0.3413193965 * s_), f(-0.0041960863 * l_ - 0.7034186147 * m_ + 1.7076147010 * s_))
    return (0, 0, 0)

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=443,447", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    try:
        ws_url = None
        deadline = time.time() + 10.0
        while time.time() < deadline:
            line = p.stdout.readline()
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)
                        if msg.get("id") == cid:
                            return msg.get("result", {})

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 447, "deviceScaleFactor": 2, "mobile": True})
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "configuration": "mobile"})
                await call("Runtime.evaluate", {"expression": "window.__preReload = true;"})
                await call("Page.reload", {"ignoreCache": True})
                r = False
                for _ in range(60):
                    r = (await call("Runtime.evaluate", {
                        "expression": "Boolean(!window.__preReload && window.TMUX_WIDGETS?.['feedback-fab'] && document.querySelectorAll('[data-fb-fab=\"1\"], .imp-fb-fab.is-floating').length === 0 && document.querySelector('header [data-feedback-btn=\"1\"]'))",
                        "returnByValue": True,
                    })).get("result", {}).get("value")
                    if r:
                        break
                    await asyncio.sleep(0.1)
                assert r, "topbar Feedback button did not mount cleanly without floating FAB"

                # 1. Standalone .imp-fb-fab touchStart -> touchEnd stops crawling and restores blue immediately.
                pos = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const host = document.createElement('div');
                      host.id = 'touch-test-host';
                      host.style.cssText = 'position:fixed;left:40px;top:160px;z-index:9999;';
                      document.body.appendChild(host);
                      window.TMUX_WIDGETS['feedback-fab'](host, { id: 'p-touch', kind: 'feedback-fab', title: 'FAB', spec: { floating: false } }, {});
                      const btn = host.querySelector('.imp-fb-fab');
                      const r = btn.getBoundingClientRect();
                      return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": pos["x"], "y": pos["y"], "id": 1}]})
                await asyncio.sleep(0.15)
                down = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const b = document.querySelector('#touch-test-host .imp-fb-fab');
                      return { pressed: b.classList.contains('is-pressed'), border: getComputedStyle(b).borderTopColor, l1: getComputedStyle(b.querySelector('.imp-bug-leg-l1')).animationName };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert down["pressed"] is True and down["l1"] == "imp-bug-leg-l", down
                r_d, g_d, b_d = parse_rgb(down["border"])
                assert r_d > 180 and r_d > g_d * 2 and r_d > b_d * 2, down

                await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
                await asyncio.sleep(0.25)
                up = None
                for _ in range(15):
                    up = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                          const b = document.querySelector('#touch-test-host .imp-fb-fab');
                          return { pressed: b.classList.contains('is-pressed'), focused: document.activeElement === b, border: getComputedStyle(b).borderTopColor, l1: getComputedStyle(b.querySelector('.imp-bug-leg-l1')).animationName };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    assert up["pressed"] is False and up["focused"] is False and up["l1"] == "none", up
                    r_u, g_u, b_u = parse_rgb(up["border"])
                    if b_u > 180 and b_u > r_u * 2:
                        break
                    await asyncio.sleep(0.05)
                assert b_u > 180 and b_u > r_u * 2, up

                # 2. Zero floating [data-fb-fab="1"] exists at 443x447 while topbar mobile-feedback button fits inside viewport and opens modal on touch tap.
                fpos = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const fabCount = document.querySelectorAll('[data-fb-fab="1"], .imp-fb-fab.is-floating').length;
                      const b = document.querySelector('button[data-action="mobile-feedback"]');
                      const r = b.getBoundingClientRect();
                      return {
                        fabCount,
                        x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2),
                        left: r.left, top: r.top, right: r.right, bottom: r.bottom, vw: window.innerWidth, vh: window.innerHeight,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert fpos["fabCount"] == 0, fpos
                assert fpos["left"] >= 0 and fpos["top"] >= 0 and fpos["right"] <= fpos["vw"] + 1 and fpos["bottom"] <= fpos["vh"] + 1, fpos
                await call("Input.synthesizeTapGesture", {"x": fpos["x"], "y": fpos["y"], "gestureSourceType": "touch"})
                for _ in range(30):
                    if (await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('.w-fb-veil.is-open'))", "returnByValue": True}))["result"]["value"]:
                        break
                    await asyncio.sleep(0.05)
                after = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      return {
                        modalOpen: Boolean(document.querySelector('.w-fb-veil.is-open')),
                        hdrBtnCount: document.querySelectorAll('header [data-feedback-btn="1"]').length,
                        fabCount: document.querySelectorAll('[data-fb-fab="1"], .imp-fb-fab.is-floating').length,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert after["modalOpen"] and after["hdrBtnCount"] == 1 and after["fabCount"] == 0, after
                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK?.close?.()"})
                await asyncio.sleep(0.2)
                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP feedback touch-release test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn feedback_screenshot_pane_body_non_blank_cdp() {
    use impromptu_models::{
        ensure_model_tables, model_from_json, upsert_models_for_provider, upsert_quota_bucket,
        ModelMeta, QuotaBucket,
    };
    use impromptu_store::Caller;

    let dir = tempfile::tempdir().unwrap();
    let saved_png = std::env::var_os("IMP_TEST_SAVE_PNG")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| dir.path().join("live_pane_shot.png"));
    let cfg_p = dir.path().join("config.toml");
    std::fs::write(&cfg_p, "[ui]\ndeveloper_mode = true\n").unwrap();

    let u = Ui::start_seeded(
        "feedback_pane_body_non_blank_cdp.db",
        |store, _db_path| {
            ensure_model_tables(store).unwrap();
            let now_ms = epoch_ms();
            let caller = Caller::new("feedback-pane-body-test");
            upsert_agent(store, "worker2", "worker", Some("task-3999"), None, None);
            upsert_quota_bucket(
                store,
                &caller,
                QuotaBucket {
                    bucket_key: "provider-a:bucket-shared".into(),
                    provider: "provider-a".into(),
                    surface: "primary".into(),
                    rollup_group: None,
                    bucket_id: "bucket-shared".into(),
                    display_name: "Primary Units Daily".into(),
                    sharing_scope: "shared".into(),
                    capacity: Some(100_000_000.0),
                    capacity_unit: Some("units".into()),
                    window: Some("20h".into()),
                    no_limit: false,
                    remaining_fraction: Some(0.42),
                    remaining_units_est: Some(42_000_000.0),
                    reset_time_ms: Some(now_ms + 3_600_000),
                    burn_pct_per_hr: Some(4.5),
                    delta_pct: Some(-1.0),
                    meta: json!({}),
                    updated_ms: now_ms,
                },
            )
            .unwrap();
            let mut meta = json!({});
            ModelMeta {
                bucket_key: Some("provider-a:bucket-shared".into()),
                in_config: true,
                ..Default::default()
            }
            .merge_into(&mut meta);
            let m = model_from_json(&json!({
                "id": "model-beta",
                "display_name": "Model Beta",
                "provider": "provider-a",
                "surface": "primary",
                "bucket_id": "bucket-shared",
                "status": "live",
                "available": true,
                "max_tokens": 1_000_000,
                "max_output_tokens": 65_536,
                "meta": meta,
            }))
            .unwrap();
            upsert_models_for_provider(store, &caller, "provider-a", &[m], now_ms).unwrap();
        },
        move |c| c.with_config_path(&cfg_p),
    )
    .await;

    let py = r#"
import asyncio, base64, json, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
saved_png = sys.argv[2]

with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1280,860", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "chrome did not expose DevTools URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        target = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(target, max_size=16 * 1024 * 1024) as ws:
                seq = 0
                errs = []
                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    cid = seq
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 1280, "height": 860, "deviceScaleFactor": 2, "mobile": False
                })
                await call("Runtime.evaluate", {"expression": "window.__preReload = true; localStorage.clear();"})
                await call("Page.reload", {"ignoreCache": True})

                # Wait for UI + switch to Models window and confirm .pane-body renders live content.
                ready = False
                for _ in range(60):
                    try:
                        ready = (await call("Runtime.evaluate", {
                            "expression": "Boolean(!window.__preReload && window.IMP?.runCmd && window.IMP_FEEDBACK && document.querySelector('header [data-feedback-btn=\"1\"]'))",
                            "returnByValue": True,
                        })).get("result", {}).get("value")
                    except AssertionError as exc:
                        if "-32000" not in str(exc):
                            raise
                        ready = False
                    if ready:
                        break
                    await asyncio.sleep(0.1)
                assert ready, "UI did not initialize"

                await call("Runtime.evaluate", {
                    "expression": "window.IMP.runCmd({ cmd: 'select-window', target: 'Models' })",
                    "awaitPromise": True,
                })

                pane_ready = None
                for _ in range(60):
                    pane_ready = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                          const pane = document.querySelector('#stage .pane[data-pane-kind="models"]:not(.is-collapsed)');
                          const body = pane?.querySelector(':scope > .pane-body');
                          if (!pane || !body) return null;
                          const br = body.getBoundingClientRect();
                          const txt = (body.textContent || '').trim();
                          if (br.width < 100 || br.height < 100 || !(txt.includes('model-beta') || txt.includes('Model Beta'))) return null;
                          return {
                            opacity: getComputedStyle(body).opacity,
                            pw: pane.getBoundingClientRect().width,
                            ph: pane.getBoundingClientRect().height,
                            bw: br.width,
                            bh: br.height,
                          };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if pane_ready and pane_ready["opacity"] == "1":
                        break
                    await asyncio.sleep(0.1)
                assert pane_ready and pane_ready["opacity"] == "1", f"Models pane-body did not settle: {pane_ready}"

                # Install shared canvas pixel-variance probe for viewport & per-pane captures.
                await call("Runtime.evaluate", {
                    "expression": """window.__measurePaneBodyShot = (perPane, withDataUrl) => {
                      const c = document.querySelector('[data-fb-canvas="1"]');
                      const pane = document.querySelector('#stage .pane[data-pane-kind="models"]');
                      const body = pane?.querySelector(':scope > .pane-body');
                      if (!c || !pane || !body || c.width < 100) return null;
                      const ctx = c.getContext('2d');
                      if (!ctx) return null;
                      const pr = pane.getBoundingClientRect();
                      const br = body.getBoundingClientRect();
                      const refL = perPane ? pr.left : 0;
                      const refT = perPane ? pr.top : 0;
                      const refW = perPane ? pr.width : (window.innerWidth || 1280);
                      const refH = perPane ? pr.height : (window.innerHeight || 860);
                      const x0 = Math.max(0, Math.floor(((br.left - refL) / refW) * c.width) + 8);
                      const y0 = Math.max(0, Math.floor(((br.top - refT) / refH) * c.height) + 8);
                      const sw = Math.max(10, Math.min(c.width - x0, Math.floor((br.width / refW) * c.width) - 16));
                      const sh = Math.max(10, Math.min(c.height - y0, Math.floor((br.height / refH) * c.height) - 16));
                      const data = ctx.getImageData(x0, y0, sw, sh).data;
                      const bgR = data[0], bgG = data[1], bgB = data[2];
                      const colors = new Set();
                      let nonBg = 0, sampled = 0;
                      for (let i = 0; i < data.length; i += 8) {
                        sampled += 1;
                        const r = data[i], g = data[i + 1], b = data[i + 2];
                        colors.add((r << 16) | (g << 8) | b);
                        if (Math.max(Math.abs(r - bgR), Math.abs(g - bgG), Math.abs(b - bgB)) > 12) nonBg += 1;
                      }
                      const out = { cw: c.width, ch: c.height, x0, y0, sw, sh, sampled, nonBg, uniqueColors: colors.size };
                      if (withDataUrl) out.dataUrl = c.toDataURL('image/png');
                      return out;
                    };""",
                })

                # 1. Trigger viewport feedback capture via top-right Feedback button and expand preview canvas.
                await call("Runtime.evaluate", {"expression": "document.querySelector('header [data-feedback-btn=\"1\"]').click()"})
                cap_ok = False
                for _ in range(40):
                    cap_ok = (await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-fb-capture=\"1\"]')?.textContent === 'Retake Viewport'",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if cap_ok:
                        break
                    await asyncio.sleep(0.05)
                assert cap_ok, "Viewport capture did not finish"

                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]').click()"})
                vp_stats = None
                for _ in range(30):
                    vp_stats = (await call("Runtime.evaluate", {
                        "expression": "window.__measurePaneBodyShot(false, true)",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if vp_stats:
                        break
                    await asyncio.sleep(0.05)
                assert vp_stats, "Viewport feedback canvas did not render"
                assert vp_stats["uniqueColors"] >= 16 and vp_stats["nonBg"] >= 100, (
                    f"Expected non-blank .pane-body in viewport feedback screenshot, got { {k: v for k, v in vp_stats.items() if k != 'dataUrl'} }"
                )

                # Save viewport PNG for artifact inspection, then close modal and verify per-pane capture too.
                b64 = vp_stats["dataUrl"].split(",", 1)[1]
                with open(saved_png, "wb") as f:
                    f.write(base64.b64decode(b64))

                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.close()"})
                await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {
                    "expression": "(() => { const p = document.querySelector('#stage .pane[data-pane-kind=\"models\"]'); const fb = window.IMP_FEEDBACK; fb.open({ targetEl: p, pane: fb.resolvePaneContext ? fb.resolvePaneContext(p) : { pane_id: p?.dataset.paneId || '', widget: 'models' } }); })()"
                })
                pane_cap_ok = False
                for _ in range(40):
                    pane_cap_ok = (await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-fb-capture=\"1\"]')?.textContent === 'Retake Pane'",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if pane_cap_ok:
                        break
                    await asyncio.sleep(0.05)
                assert pane_cap_ok, "Per-pane capture did not finish"

                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]').click()"})
                pane_stats = None
                for _ in range(30):
                    pane_stats = (await call("Runtime.evaluate", {
                        "expression": "window.__measurePaneBodyShot(true, false)",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if pane_stats:
                        break
                    await asyncio.sleep(0.05)
                assert pane_stats, "Per-pane feedback canvas did not render"
                assert pane_stats["uniqueColors"] >= 16 and pane_stats["nonBg"] >= 100, (
                    f"Expected non-blank .pane-body in per-pane feedback screenshot, got {pane_stats}"
                )
                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    let saved_s = saved_png.to_string_lossy().to_string();
    if let Some(out) = run_cdp_python_script(py, &[&url, &saved_s]).await {
        assert!(
            out.status.success(),
            "Chrome CDP feedback .pane-body non-blank test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn feedback_mobile_capture_and_pinch_pan_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    std::fs::write(&cfg_p, "[ui]\ndeveloper_mode = true\n").unwrap();
    let u = Ui::start_cfg("feedback_mobile_pinch_pan.db", {
        let cfg_p = cfg_p.clone();
        move |c| c.with_config_path(&cfg_p)
    })
    .await;

    let py = r#"
import asyncio, base64, io, json, os, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)
with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=443,861", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next((t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page"), ws_url)

        async def run():
            async with websockets.connect(page_ws, max_size=32 * 1024 * 1024) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    await ws.send(json.dumps({"id": mid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)
                        if msg.get("id") == mid:
                            assert "error" not in msg, f"{method} failed: {msg}"
                            return msg["result"]

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 443, "height": 861, "deviceScaleFactor": 2.4375, "mobile": True, "hasTouch": True,
                })
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})

                ready = False
                for _ in range(80):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(window.IMP_FEEDBACK && document.querySelector('header [data-feedback-btn=\"1\"]') && document.querySelector('#stage .pane'))",
                        "returnByValue": True,
                    })
                    if r.get("result", {}).get("value"):
                        ready = True
                        break
                    await asyncio.sleep(0.1)
                assert ready, "Mobile UI did not boot"
                await asyncio.sleep(0.3)

                # Helper to decode captured canvas PNG & sample topbar + pane region inside the SVG capture.
                await call("Runtime.evaluate", {
                    "expression": """window.__inspectCapture = async () => {
                      const c = document.querySelector('[data-fb-canvas="1"]');
                      if (!c) return null;
                      const url = c.toDataURL('image/png');
                      const img = new Image();
                      await new Promise((res, rej) => { img.onload = res; img.onerror = rej; img.src = url; });
                      const off = document.createElement('canvas');
                      off.width = img.width; off.height = img.height;
                      const ctx = off.getContext('2d');
                      ctx.drawImage(img, 0, 0);
                      // Sample topbar center row (y ~ 4% of height) and body center (y ~ 40% of height).
                      const topData = ctx.getImageData(0, Math.round(img.height * 0.025), img.width, 1).data;
                      let blueBrandPx = 0;
                      for (let i = 0; i < Math.min(img.width, Math.round(img.width * 0.25)) * 4; i += 4) {
                        if (topData[i + 2] > topData[i] + 35 && topData[i + 2] > 170) blueBrandPx++;
                      }
                      const bodyData = ctx.getImageData(
                        Math.round(img.width * 0.1), Math.round(img.height * 0.25),
                        Math.round(img.width * 0.8), Math.round(img.height * 0.23)
                      ).data;
                      const samples = [];
                      let redBandPx = 0;
                      for (let i = 0; i < bodyData.length; i += 4) {
                        if (bodyData[i] > 180 && bodyData[i + 1] < 80 && bodyData[i + 2] < 80) redBandPx++;
                        if (i % 400 === 0) samples.push(bodyData[i], bodyData[i+1], bodyData[i+2]);
                      }
                      return { w: img.width, h: img.height, blueBrandPx, redBandPx, samples };
                    }"""
                })

                # 1. Capture at scrollTop = 0, check mobile topbar fidelity (no desktop blue "• tmux" pill) & canvas aspect ratio!
                await call("Runtime.evaluate", {"expression": "document.querySelector('header [data-feedback-btn=\"1\"]').click()"})
                for _ in range(40):
                    ok = (await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-fb-capture=\"1\"]')?.textContent === 'Retake Viewport'",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ok:
                        break
                    await asyncio.sleep(0.05)
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]').click()"})
                await asyncio.sleep(0.25)

                shot1 = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                      const c = document.querySelector('[data-fb-canvas="1"]');
                      const st = document.querySelector('.w-fb-canvas-stage');
                      const cr = c.getBoundingClientRect();
                      const sr = st.getBoundingClientRect();
                      const nw = Number(c.dataset.fbNaturalW || 0);
                      const nh = Number(c.dataset.fbNaturalH || 0);
                      const cap = await window.__inspectCapture();
                      return {
                        cw: cr.width, ch: cr.height, sw: sr.width, sh: sr.height,
                        nw, nh,
                        aspectRatioDiff: Math.abs((cr.width / Math.max(1, cr.height)) - (nw / Math.max(1, nh))),
                        fitsStage: cr.height <= sr.height + 1 && cr.width <= sr.width + 1,
                        blueBrandPx: cap.blueBrandPx,
                        redBandPx: cap.redBandPx,
                        samples: cap.samples,
                      };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert shot1["nw"] >= 800 and shot1["nh"] >= 1600, shot1
                assert shot1["aspectRatioDiff"] <= 0.03, f"Portrait canvas aspect ratio squashed: {shot1}"
                assert shot1["fitsStage"] is True, shot1
                assert shot1["blueBrandPx"] == 0, f"Mobile capture leaked desktop '.brand' pill: {shot1}"
                assert shot1["redBandPx"] == 0, shot1

                # 2. Test 2-finger pinch-zoom starting in the .w-fb-canvas-stage gutters outside c's left/right bounds!
                geom = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const cr = document.querySelector('[data-fb-canvas="1"]').getBoundingClientRect();
                      const sr = document.querySelector('.w-fb-canvas-stage').getBoundingClientRect();
                      return {
                        cx: Math.round(cr.left + cr.width / 2),
                        cy: Math.round(cr.top + cr.height / 2),
                        leftGutterX: Math.round(sr.left + Math.max(16, (cr.left - sr.left) / 2)),
                        rightGutterX: Math.round(cr.right + Math.max(16, (sr.right - cr.right) / 2)),
                        cLeft: cr.left,
                        cRight: cr.right,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert geom["leftGutterX"] < geom["cLeft"] - 8 and geom["rightGutterX"] > geom["cRight"] + 8, geom
                cx, cy = geom["cx"], geom["cy"]
                await call("Input.dispatchTouchEvent", {
                    "type": "touchStart",
                    "touchPoints": [
                        {"x": geom["leftGutterX"], "y": cy, "id": 10},
                        {"x": geom["rightGutterX"], "y": cy, "id": 11},
                    ],
                })
                await call("Input.dispatchTouchEvent", {
                    "type": "touchMove",
                    "touchPoints": [
                        {"x": geom["leftGutterX"] - 45, "y": cy - 10, "id": 10},
                        {"x": geom["rightGutterX"] + 45, "y": cy + 10, "id": 11},
                    ],
                })
                await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
                await asyncio.sleep(0.1)

                zoomed = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const c = document.querySelector('[data-fb-canvas="1"]');
                      const hud = document.querySelector('[data-fb-zoom-reset="1"]');
                      return {
                        zoom: Number(c.dataset.fbZoom || '1'),
                        panX: Number(c.dataset.fbPanX || '0'),
                        panY: Number(c.dataset.fbPanY || '0'),
                        cw: c.getBoundingClientRect().width,
                        hudHidden: hud ? hud.hidden : true,
                        hudText: hud ? hud.textContent : '',
                        shotHdr: document.querySelector('[data-fb-shot-toggle="1"]').textContent,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert zoomed["zoom"] > 1.25, f"Stage-gutter 2-finger pinch did not zoom: {zoomed}"
                assert zoomed["cw"] > shot1["cw"] + 20, f"Zoomed portrait canvas did not expand across stage: {zoomed}"
                assert "0 marks" in zoomed["shotHdr"], f"Stage-gutter pinch left stray mark: {zoomed}"
                assert zoomed["hudHidden"] is False and "Reset" in zoomed["hudText"], zoomed

                # 1-finger touch annotation while zoomed adds a mark cleanly.
                await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": cx - 30, "y": cy - 20, "id": 12}]})
                await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": cx + 35, "y": cy + 25, "id": 12}]})
                await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
                await asyncio.sleep(0.1)
                after_mark = (await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]').textContent",
                    "returnByValue": True,
                }))["result"]["value"]
                assert "1 mark" in after_mark, after_mark

                # Tap zoom-reset HUD restores 1.0x and hides HUD.
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-zoom-reset=\"1\"]').click()"})
                reset_state = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const c = document.querySelector('[data-fb-canvas="1"]');
                      const hud = document.querySelector('[data-fb-zoom-reset="1"]');
                      return { zoom: Number(c.dataset.fbZoom || '0'), hudHidden: hud ? hud.hidden : false };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert reset_state["zoom"] == 1 and reset_state["hudHidden"] is True, reset_state

                # 2b. Verify short mobile viewport (443x447) preserves exact portrait aspect ratio without horizontal stretch!
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 443, "height": 447, "deviceScaleFactor": 2.4375, "mobile": True, "hasTouch": True,
                })
                await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-capture=\"1\"]').click()"})
                for _ in range(40):
                    ok = (await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-fb-capture=\"1\"]')?.textContent === 'Retake Viewport'",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ok:
                        break
                    await asyncio.sleep(0.05)
                await asyncio.sleep(0.15)
                short_vp = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const c = document.querySelector('[data-fb-canvas="1"]');
                      const cr = c.getBoundingClientRect();
                      const nw = Number(c.dataset.fbNaturalW || 0);
                      const nh = Number(c.dataset.fbNaturalH || 0);
                      return {
                        cw: cr.width, ch: cr.height, nw, nh,
                        aspectRatioDiff: Math.abs((cr.width / Math.max(1, cr.height)) - (nw / Math.max(1, nh))),
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert short_vp["aspectRatioDiff"] <= 0.03, f"Short 443x447 portrait canvas aspect ratio distorted: {short_vp}"

                # Restore 443x861 for scroll-offset red-band oracle.
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 443, "height": 861, "deviceScaleFactor": 2.4375, "mobile": True, "hasTouch": True,
                })
                await asyncio.sleep(0.1)

                # 3. Close modal, inject tall scrollable content inside .pane-body, verify red-band absent at scrollTop=0 and present at scrollTop=480!
                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.close()"})
                await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const pb = document.querySelector('#stage .pane .pane-body');
                      const sentinel = document.createElement('div');
                      sentinel.style.cssText = 'flex:0 0 auto;min-height:1400px;height:1400px;background:linear-gradient(#ffffff 0%,#ffffff 42%,#dc2626 45%,#dc2626 100%)';
                      pb.prepend(sentinel);
                      pb.scrollTop = 0;
                    })()"""
                })
                await call("Runtime.evaluate", {"expression": "document.querySelector('header [data-feedback-btn=\"1\"]').click()"})
                for _ in range(40):
                    ok = (await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-fb-capture=\"1\"]')?.textContent === 'Retake Viewport'",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ok:
                        break
                    await asyncio.sleep(0.05)
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]').click()"})
                await asyncio.sleep(0.2)
                shot_unscrolled = (await call("Runtime.evaluate", {
                    "expression": "window.__inspectCapture()",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert shot_unscrolled["redBandPx"] == 0, f"Red band appeared at scrollTop=0: {shot_unscrolled}"

                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.close()"})
                await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {"expression": "document.querySelector('#stage .pane .pane-body').scrollTop = 480"})
                await call("Runtime.evaluate", {"expression": "document.querySelector('header [data-feedback-btn=\"1\"]').click()"})
                for _ in range(40):
                    ok = (await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-fb-capture=\"1\"]')?.textContent === 'Retake Viewport'",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ok:
                        break
                    await asyncio.sleep(0.05)
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]').click()"})
                await asyncio.sleep(0.25)
                shot_scrolled = (await call("Runtime.evaluate", {
                    "expression": "window.__inspectCapture()",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert shot_scrolled["redBandPx"] > 500, f"Scrolled .pane-body capture snapped back to scrollTop=0 (missing #dc2626 band): {shot_scrolled}"

                # 4. Desktop wheel-zoom + Space-drag pan check (1280x860).
                await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 1280, "height": 860, "deviceScaleFactor": 2, "mobile": False, "hasTouch": False,
                })
                await asyncio.sleep(0.2)
                dgeom = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const r = document.querySelector('[data-fb-canvas="1"]').getBoundingClientRect();
                      return { cx: Math.round(r.left + r.width / 2), cy: Math.round(r.top + r.height / 2) };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                for _ in range(6):
                    await call("Input.dispatchMouseEvent", {
                        "type": "mouseWheel", "x": dgeom["cx"], "y": dgeom["cy"], "deltaX": 0, "deltaY": -120,
                    })
                await call("Input.dispatchKeyEvent", {
                    "type": "keyDown", "key": " ", "code": "Space", "windowsVirtualKeyCode": 32,
                })
                await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": dgeom["cx"], "y": dgeom["cy"]})
                await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": dgeom["cx"], "y": dgeom["cy"], "button": "left", "clickCount": 1})
                await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": dgeom["cx"] + 40, "y": dgeom["cy"] + 60, "buttons": 1})
                await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": dgeom["cx"] + 40, "y": dgeom["cy"] + 60, "button": "left", "clickCount": 1})
                await call("Input.dispatchKeyEvent", {
                    "type": "keyUp", "key": " ", "code": "Space", "windowsVirtualKeyCode": 32,
                })
                d_zoom = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const c = document.querySelector('[data-fb-canvas="1"]');
                      return { zoom: Number(c.dataset.fbZoom || '1'), panX: Number(c.dataset.fbPanX || '0'), panY: Number(c.dataset.fbPanY || '0') };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert d_zoom["zoom"] > 1.8 and abs(d_zoom["panY"]) > 10, f"Desktop wheel/Space-pan failed: {d_zoom}"
                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP mobile capture & pinch/pan test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn feedback_modal_long_summary_and_spacing_z_order_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let cap_out = dir.path().join("long_captured.json");
    let cap_script = dir.path().join("capture.py");
    std::fs::write(
        &cap_script,
        format!(
            r#"#!/usr/bin/env python3
import json, sys
with open({out_q:?}, "a") as f:
    f.write(sys.stdin.read().strip() + "\n")
print(json.dumps({{"ok": True}}))
"#,
            out_q = cap_out.to_string_lossy()
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&cap_script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&cap_script, perms).unwrap();

    let cfg_p = dir.path().join("config.toml");
    std::fs::write(
        &cfg_p,
        format!(
            "[ui]\ndeveloper_mode = true\n\n[ui.feedback]\nscript = {:?}\n",
            cap_script.to_string_lossy()
        ),
    )
    .unwrap();

    let u = Ui::start_cfg("feedback_modal_long_spacing_cdp.db", {
        let cfg_p = cfg_p.clone();
        move |c| c.with_config_path(&cfg_p)
    })
    .await;

    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "chrome failed to expose CDP"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=16_000_000) as ws:
                mid = 0
                errs = []
                async def call(m, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": m, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg["result"]
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)

                await call("Runtime.enable")
                await call("Page.enable")
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(window.IMP_FEEDBACK && document.querySelector('#stage .pane'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.15)

                # 1. Desktop 1440x900: focused <=720px sheet, widens cleanly when expanded, and footer beats .app footer z-order.
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 2, "mobile": False})
                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.open()", "awaitPromise": True})
                await asyncio.sleep(0.35)
                d_col = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const host = document.querySelector('[data-feedback-host="1"]');
                      const modal = host?.querySelector('imp-feedback-modal');
                      const layer = document.querySelector('.tmux-floating-layer');
                      const sheet = document.querySelector('.w-fb-sheet');
                      const fields = Array.from(document.querySelectorAll('.w-fb-field')).map(f => f.getBoundingClientRect());
                      const title = document.querySelector('[data-fb-title="1"]');
                      return {
                        mountedInHost: Boolean(modal),
                        layerZ: layer ? Number(getComputedStyle(layer).zIndex) : 0,
                        sheetW: sheet.getBoundingClientRect().width,
                        fieldGap: fields[1].top - fields[0].bottom,
                        maxLength: title.maxLength,
                        has200Counter: sheet.textContent.includes('/200'),
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert d_col["mountedInHost"] is True and d_col["layerZ"] >= 60, d_col
                assert 500 <= d_col["sheetW"] <= 721, d_col
                assert d_col["fieldGap"] >= 12, d_col
                assert d_col["maxLength"] < 0 and d_col["has200Counter"] is False, d_col

                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]').click()"})
                await asyncio.sleep(0.25)
                d_exp = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const sheet = document.querySelector('.w-fb-sheet');
                      const chk = document.querySelector('[data-fb-diag="1"]').getBoundingClientRect();
                      const send = document.querySelector('[data-fb-submit="1"]').getBoundingClientRect();
                      const elChk = document.elementFromPoint(chk.left + chk.width / 2, chk.top + chk.height / 2);
                      const elSend = document.elementFromPoint(send.left + send.width / 2, send.top + send.height / 2);
                      return {
                        sheetW: sheet.getBoundingClientRect().width,
                        chkInsideSheet: Boolean(elChk && sheet.contains(elChk)),
                        sendInsideSheet: Boolean(elSend && sheet.contains(elSend)),
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert 960 <= d_exp["sheetW"] <= 1041, d_exp
                assert d_exp["chkInsideSheet"] and d_exp["sendInsideSheet"], d_exp

                # 2. Mobile 443x447: zero footer occlusion when expanded, 2-col shot actions fit cleanly, Shift+Enter newline + >200-char submit.
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 447, "deviceScaleFactor": 2, "mobile": True})
                await asyncio.sleep(0.2)
                m_exp = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const sheet = document.querySelector('.w-fb-sheet');
                      const sr = sheet.getBoundingClientRect();
                      const footer = document.querySelector('.w-fb-footer');
                      const chk = document.querySelector('[data-fb-diag="1"]').getBoundingClientRect();
                      const send = document.querySelector('[data-fb-submit="1"]').getBoundingClientRect();
                      const elChk = document.elementFromPoint(chk.left + chk.width / 2, chk.top + chk.height / 2);
                      const elSend = document.elementFromPoint(send.left + send.width / 2, send.top + send.height / 2);
                      const hdr = document.querySelector('.w-fb-shot-hdr').getBoundingClientRect();
                      const actions = document.querySelector('.w-fb-shot-actions').getBoundingClientRect();
                      return {
                        sheetRight: sr.right,
                        footerScrollW: footer.scrollWidth,
                        footerClientW: footer.clientWidth,
                        chkInsideSheet: Boolean(elChk && sheet.contains(elChk)),
                        sendInsideSheet: Boolean(elSend && sheet.contains(elSend)),
                        actionsFitHdr: actions.right <= hdr.right + 1 && actions.bottom <= hdr.bottom + 1,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert m_exp["sheetRight"] <= 443, m_exp
                assert m_exp["footerScrollW"] <= m_exp["footerClientW"] + 1, m_exp
                assert m_exp["chkInsideSheet"] and m_exp["sendInsideSheet"], m_exp
                assert m_exp["actionsFitHdr"], m_exp

                # Collapse shot, test Shift+Enter newline + 320-char summary auto-grow and Enter submit.
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]').click()"})
                await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-title=\"1\"]').focus()"})
                await call("Input.insertText", {"text": "First line of a much longer feedback summary"})
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "modifiers": 8, "text": "\r"})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "modifiers": 8})
                long_tail = " continued with enough concrete detail to exceed two hundred characters easily " + ("x" * 195)
                await call("Input.insertText", {"text": long_tail})
                await asyncio.sleep(0.1)
                pre_submit = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const t = document.querySelector('[data-fb-title="1"]');
                      return {
                        open: window.IMP_FEEDBACK.isOpen(),
                        len: t.value.length,
                        hasNewline: t.value.includes('\\n'),
                        h: t.getBoundingClientRect().height,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert pre_submit["open"] is True, pre_submit
                assert pre_submit["len"] > 300 and pre_submit["hasNewline"] is True, pre_submit
                assert pre_submit["h"] > 44, pre_submit

                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})
                sent_ok = False
                for _ in range(50):
                    sent_ok = (await call("Runtime.evaluate", {
                        "expression": "window.IMP_FEEDBACK.isOpen() === false && Boolean(document.querySelector('#floatingLayer [data-widget-kind=\"toast\"] imp-toast[data-fb-toast=\"ok\"]'))",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if sent_ok:
                        break
                    await asyncio.sleep(0.05)
                assert sent_ok is True, "long summary Enter submit did not finish with ok toast"
                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP long summary & spacing/z-order test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut raw = String::new();
        for _ in 0..100 {
            if let Ok(s) = std::fs::read_to_string(&cap_out) {
                if !s.trim().is_empty() {
                    raw = s;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let row: serde_json::Value = serde_json::from_str(raw.lines().last().unwrap()).unwrap();
        let title = row["title"].as_str().unwrap_or("");
        assert!(title.chars().count() > 300 && title.contains('\n'), "unexpected title: {title:?}");
    }

    u.end().await;
}

#[tokio::test]
async fn feedback_fab_modal_autohide_composer_clearance_and_single_header_popup_cdp() {
    if !require_chrome_or_skip("feedback_modal_test") {
        return;
    }
    let u = Ui::start_cfg("fb_wave4a_cdp.db", |c| c).await;

    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                async def call(m, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": m, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            if "error" in msg: raise RuntimeError(msg["error"])
                            return msg["result"]
                await call("Runtime.enable")
                await call("Page.enable")
                for _ in range(50):
                    r = await call("Runtime.evaluate", {"expression": "Boolean(window.IMP && window.IMP_FEEDBACK && document.querySelector('#stage .pane'))", "returnByValue": True})
                    if r["result"]["value"]: break
                    await asyncio.sleep(0.1)

                # Enable devMode: live shell mounts ZERO floating FAB (top-right button never overlaps composer Send), while standalone <imp-feedback-fab> still auto-hides for modals & clears [data-composer-send="1"].
                await call("Runtime.evaluate", {"expression": """(() => {
                    localStorage.removeItem('impromptu.feedbackFabPos');
                    const sendBtn = document.createElement('button');
                    sendBtn.type = 'button';
                    sendBtn.className = 'imp-composer-btn is-icon-only';
                    sendBtn.setAttribute('data-composer-send', '1');
                    sendBtn.style.cssText = 'position:fixed; right:16px; bottom:8px; width:44px; height:32px; z-index:10;';
                    document.body.appendChild(sendBtn);
                    window.IMP_FEEDBACK.setDevMode(true);
                })()"""})
                await asyncio.sleep(0.25)
                fab_clear = (await call("Runtime.evaluate", {"expression": """(() => {
                    const liveFabs = document.querySelectorAll('.imp-fb-fab.is-floating').length;
                    const topFb = document.querySelector('header [data-feedback-btn="1"]');
                    const sendBtn = document.querySelector('[data-composer-send="1"]');
                    const tr = topFb.getBoundingClientRect();
                    const sr = sendBtn.getBoundingClientRect();
                    const overlaps = tr.left < sr.right && tr.right > sr.left && tr.top < sr.bottom && tr.bottom > sr.top;
                    return { liveFabs, w: Math.round(tr.width), display: getComputedStyle(topFb).display, overlaps };
                })()""", "returnByValue": True}))["result"]["value"]
                assert fab_clear["liveFabs"] == 0 and fab_clear["w"] >= 70 and fab_clear["display"] != "none" and not fab_clear["overlaps"], fab_clear

                # Open a generic popup modal and verify zero floating FAB in live shell before & after closing.
                await call("Runtime.evaluate", {"expression": "window.IMP.popup('settings', 'Settings')"})
                await asyncio.sleep(0.35)
                assert (await call("Runtime.evaluate", {
                    "expression": "document.querySelectorAll('.imp-fb-fab.is-floating').length === 0",
                    "returnByValue": True,
                }))["result"]["value"] is True
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"popup-close\"]')?.click()"})
                await asyncio.sleep(0.25)
                assert (await call("Runtime.evaluate", {"expression": "document.querySelectorAll('.imp-fb-fab.is-floating').length === 0", "returnByValue": True}))["result"]["value"]

                # Open feedback-modal via I().popup: verify single .imp-popup-hdr (no nested double header) + 443x511 ergonomics.
                await call("Runtime.evaluate", {"expression": "window.IMP.popup('feedback-modal', 'Send Feedback')"})
                await asyncio.sleep(0.35)
                fb_pop = (await call("Runtime.evaluate", {"expression": """(() => {
                    return {
                        hdrCount: document.querySelectorAll('imp-popup.is-open .imp-popup-hdr').length,
                        openPopups: document.querySelectorAll('imp-popup.is-open').length,
                        openPaneBtns: document.querySelectorAll('imp-popup.is-open [data-action="popup-split-pane"]').length,
                        liveFabs: document.querySelectorAll('.imp-fb-fab.is-floating').length,
                    };
                })()""", "returnByValue": True}))["result"]["value"]
                assert fb_pop["hdrCount"] == 1 and fb_pop["openPopups"] == 1 and fb_pop["openPaneBtns"] == 0 and fb_pop["liveFabs"] == 0, fb_pop

                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})
                await asyncio.sleep(0.25)
                fb_mob = (await call("Runtime.evaluate", {"expression": """(() => {
                    const inp = document.querySelector('.w-fb-input, .w-fb-textarea');
                    const sendBtn = document.querySelector('.w-fb-footer button[type="submit"], .w-fb-send-btn');
                    const ir = inp?.getBoundingClientRect();
                    const sr = sendBtn?.getBoundingClientRect();
                    return {
                        inpVisible: Boolean(ir && ir.top >= 0 && ir.bottom <= 511),
                        sendVisible: Boolean(sr && sr.bottom <= 511),
                    };
                })()""", "returnByValue": True}))["result"]["value"]
                assert fb_mob["inpVisible"] and fb_mob["sendVisible"], fb_mob

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP Wave 4A feedback FAB/modal/skills test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn topbar_feedback_bug_icon_matches_sibling_header_icons_cdp() {
    if !require_chrome_or_skip("feedback_modal_test") {
        return;
    }
    let u = Ui::start_cfg("fb_topbar_icon_cdp.db", |c| c).await;

    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg["result"]
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])

                await call("Runtime.enable")
                await call("Page.enable")
                for _ in range(50):
                    ready = (await call("Runtime.evaluate", {
                        "expression": """(() => Boolean(
                            document.querySelector('header [data-action="mobile-feedback"] svg')
                            && document.querySelector('header .w-omni-btn svg')
                            && document.querySelector('header .w-theme-toggle-btn svg')
                            && document.querySelector('header .w-refresh-btn svg')
                            && document.querySelector('header .w-settings-btn svg')
                        ))()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ready:
                        break
                    await asyncio.sleep(0.1)
                assert ready, "Topbar header icon buttons did not mount in time"

                viewports = [
                    ("mobile_443", 443, 511, 2, True),
                    ("desktop_1440", 1440, 900, 1, False),
                    ("desktop_1920", 1920, 2092, 1, False),
                ]
                for theme in ("light", "dark"):
                    await call("Runtime.evaluate", {
                        "expression": f"window.IMP.theme.set('{theme}')"
                    })
                    await asyncio.sleep(0.1)
                    for name, vw, vh, dpr, is_mob in viewports:
                        await call("Emulation.setDeviceMetricsOverride", {
                            "width": vw, "height": vh, "deviceScaleFactor": dpr, "mobile": is_mob
                        })
                        await asyncio.sleep(0.15)
                        snap = (await call("Runtime.evaluate", {
                            "expression": """(() => {
                              const readIcon = (sel) => {
                                const svg = document.querySelector(sel);
                                if (!svg) return null;
                                const r = svg.getBoundingClientRect();
                                return {
                                  w: Math.round(r.width * 100) / 100,
                                  h: Math.round(r.height * 100) / 100,
                                  viewBox: svg.getAttribute('viewBox'),
                                  strokeWidth: svg.getAttribute('stroke-width') || getComputedStyle(svg).strokeWidth,
                                };
                              };
                              return {
                                feedback: readIcon('header [data-action="mobile-feedback"] svg'),
                                search: readIcon('header .w-omni-btn svg'),
                                theme: readIcon('header .w-theme-toggle-btn svg'),
                                refresh: readIcon('header .w-refresh-btn svg'),
                                settings: readIcon('header .w-settings-btn svg'),
                              };
                            })()""",
                            "returnByValue": True,
                        }))["result"]["value"]
                        fb = snap["feedback"]
                        assert fb is not None, (name, theme, snap)
                        assert fb["viewBox"] == "0 0 24 24", (name, theme, fb)
                        assert str(fb["strokeWidth"]) == "1.75", (name, theme, fb)
                        for sib_name in ("theme", "refresh", "settings"):
                            sib = snap[sib_name]
                            assert sib is not None, (name, theme, sib_name, snap)
                            assert abs(fb["w"] - sib["w"]) <= 1.0 and abs(fb["h"] - sib["h"]) <= 1.0, (
                                f"{name}/{theme}: feedback {fb} != {sib_name} {sib}"
                            )
                        search = snap["search"]
                        assert search is not None and abs(fb["w"] - search["w"]) <= 2.0 and abs(fb["h"] - search["h"]) <= 2.0, (
                            f"{name}/{theme}: feedback {fb} vs search {search}"
                        )
                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP topbar feedback icon size/stroke test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn feedback_tap_preserves_open_modals_popovers_and_active_work_cdp() {
    if !require_chrome_or_skip("feedback_modal_test") {
        return;
    }
    let u = Ui::start_cfg("fb_non_destructive_tap_cdp.db", |c| c).await;

    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=443,511", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg["result"]
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])

                async def tap_feedback_btn():
                    rect = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const btn = document.querySelector('header button[data-action="mobile-feedback"]');
                            if (!btn) return null;
                            const r = btn.getBoundingClientRect();
                            return { x: r.left + r.width / 2, y: r.top + r.height / 2, w: r.width, h: r.height };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    assert rect and rect["w"] > 0 and rect["h"] > 0, rect
                    await call("Input.dispatchMouseEvent", {
                        "type": "mousePressed", "x": rect["x"], "y": rect["y"], "button": "left", "clickCount": 1
                    })
                    await call("Input.dispatchMouseEvent", {
                        "type": "mouseReleased", "x": rect["x"], "y": rect["y"], "button": "left", "clickCount": 1
                    })

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True
                })
                for _ in range(50):
                    ready = (await call("Runtime.evaluate", {
                        "expression": """Boolean(
                            window.IMP && window.IMP_FEEDBACK && window.IMP_COMPONENTS
                            && document.querySelector('header button[data-action="mobile-feedback"]')
                            && document.querySelector('#stage .pane')
                        )""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ready:
                        break
                    await asyncio.sleep(0.1)
                assert ready, "Mobile UI shell did not mount in time"

                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.setDevMode(true)"})
                await asyncio.sleep(0.2)

                # Case 1: Open ImpMenu + ImpComposer popover + FilterBar autocomplete with active input text.
                await call("Runtime.evaluate", {"expression": """(() => {
                    const C = window.IMP_COMPONENTS;
                    const host = document.createElement('div');
                    host.id = 'test-overlay-host';
                    host.style.cssText = 'position:fixed; left:12px; top:60px; z-index:45; display:flex; flex-direction:column; gap:8px; width:280px;';
                    document.body.appendChild(host);

                    const anchor = document.createElement('button');
                    anchor.type = 'button';
                    anchor.id = 'test-menu-anchor';
                    anchor.textContent = 'MenuAnchor';
                    host.appendChild(anchor);
                    const menu = C.createMenu({
                        anchor,
                        items: [{ id: 'keep', label: 'Keep Open', onSelect: () => {} }],
                    });
                    menu.id = 'test-imp-menu';
                    host.appendChild(menu);
                    menu.open();

                    const fb = C.createFilterBar({
                        placeholder: 'Filter work',
                        facets: [{ key: 'status', label: 'Status', values: ['active', 'done'] }],
                        onChange: () => {},
                    });
                    fb.id = 'test-filter-bar';
                    host.appendChild(fb);
                    const fInp = fb.querySelector('input');

                    const cmp = C.createComposer({ placeholder: 'Draft message', rich: true });
                    cmp.id = 'test-composer';
                    host.appendChild(cmp);
                    cmp.querySelector('[data-cmp-act="more"]')?.click();
                    cmp.querySelector('[data-cmp-act="emoji"]')?.click();
                    window.IMP_PET?.open?.();
                })()"""})
                await asyncio.sleep(0.1)
                await call("Runtime.evaluate", {"expression": """(() => {
                    const fInp = document.querySelector('#test-filter-bar input');
                    if (fInp) {
                        fInp.focus();
                        fInp.value = 'status:';
                        fInp.dispatchEvent(new Event('input', { bubbles: true }));
                    }
                })()"""})
                await asyncio.sleep(0.2)
                before_tap = (await call("Runtime.evaluate", {"expression": """(() => ({
                    menuOpen: Boolean(document.querySelector('#test-imp-menu.is-open')),
                    acOpen: Boolean(document.querySelector('#test-filter-bar .imp-filter-ac:not([hidden])')),
                    emojiPopClass: document.querySelector('#test-composer [data-cmp-emoji-pop]')?.className || '',
                    petOpen: Boolean(document.querySelector('.imp-pet-popover:not([hidden])')),
                }))()""", "returnByValue": True}))["result"]["value"]
                assert before_tap["menuOpen"] and before_tap["acOpen"] and before_tap["emojiPopClass"] and "hidden" not in before_tap["emojiPopClass"], before_tap

                await tap_feedback_btn()
                c1 = None
                for _ in range(30):
                    c1 = (await call("Runtime.evaluate", {"expression": """(() => {
                        const fbOpen = Boolean(document.querySelector('[data-fb-modal="1"].is-open'));
                        const menuOpen = Boolean(document.querySelector('#test-imp-menu.is-open'));
                        const acOpen = Boolean(document.querySelector('#test-filter-bar .imp-filter-ac:not([hidden])'));
                        const emojiOpen = Boolean(document.querySelector('#test-composer .imp-cmp-emoji-pop:not(.hidden)'));
                        const petStillOpen = !window.IMP_PET || !document.querySelector('.imp-pet-popover') || Boolean(document.querySelector('.imp-pet-popover:not([hidden])'));
                        const fVal = document.querySelector('#test-filter-bar input')?.value || '';
                        const hasShot = Boolean(document.querySelector('[data-fb-clear-shot="1"]'));
                        return { fbOpen, menuOpen, acOpen, emojiOpen, petStillOpen, fVal, hasShot };
                    })()""", "returnByValue": True}))["result"]["value"]
                    if c1["hasShot"]:
                        break
                    await asyncio.sleep(0.1)
                assert c1["fbOpen"] and c1["menuOpen"] and c1["acOpen"] and c1["emojiOpen"] and c1["petStillOpen"] and c1["fVal"] == "status:" and c1["hasShot"], c1

                # Press Escape while ImpMenu/Pet/Composer are open underneath Feedback -> closes Feedback ONLY!
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
                await asyncio.sleep(0.25)
                c1_after = (await call("Runtime.evaluate", {"expression": """(() => {
                    const fbOpen = Boolean(document.querySelector('[data-fb-modal="1"].is-open'));
                    const menuOpen = Boolean(document.querySelector('#test-imp-menu.is-open'));
                    const emojiOpen = Boolean(document.querySelector('#test-composer .imp-cmp-emoji-pop:not(.hidden)'));
                    const petStillOpen = !window.IMP_PET || !document.querySelector('.imp-pet-popover') || Boolean(document.querySelector('.imp-pet-popover:not([hidden])'));
                    const fVal = document.querySelector('#test-filter-bar input')?.value || '';
                    window.IMP_PET?.close?.();
                    document.getElementById('test-overlay-host')?.remove();
                    return { fbOpen, menuOpen, emojiOpen, petStillOpen, fVal };
                })()""", "returnByValue": True}))["result"]["value"]
                assert (not c1_after["fbOpen"]) and c1_after["menuOpen"] and c1_after["emojiOpen"] and c1_after["petStillOpen"] and c1_after["fVal"] == "status:", c1_after

                # Case 2: document.body ImpPopup modal open (.app.inert === true) with focused input.
                await call("Runtime.evaluate", {"expression": """(() => {
                    const C = window.IMP_COMPONENTS;
                    const wrap = document.createElement('div');
                    const inp = document.createElement('input');
                    inp.id = 'test-modal-inp';
                    inp.value = 'wip setting value';
                    wrap.appendChild(inp);
                    const pop = C.createPopup({
                        id: 'test-settings-modal',
                        title: 'Confirm Setting',
                        content: wrap,
                        open: false,
                    });
                    document.body.appendChild(pop);
                    pop.open();
                    inp.focus();
                })()"""})
                await asyncio.sleep(0.25)

                await tap_feedback_btn()
                await asyncio.sleep(0.55)

                c2 = (await call("Runtime.evaluate", {"expression": """(() => {
                    const modal = document.getElementById('test-settings-modal');
                    const modalInp = document.getElementById('test-modal-inp');
                    const fbModal = document.querySelector('[data-fb-modal="1"]');
                    const app = document.querySelector('.app');
                    const layer = document.querySelector('.tmux-floating-layer');
                    const titleEl = document.querySelector('[data-fb-title="1"]');
                    if (titleEl) {
                        titleEl.focus();
                        titleEl.value = 'Bug while modal open';
                    }
                    return {
                        modalStillOpen: Boolean(modal?.isOpen?.() && modal.classList.contains('is-open')),
                        modalInert: Boolean(modal?.inert),
                        modalVal: modalInp?.value || '',
                        fbOpen: Boolean(fbModal?.classList.contains('is-open')),
                        fbInert: Boolean(fbModal?.inert || fbModal?.closest('[inert]')),
                        appInert: Boolean(app?.inert),
                        layerZ: layer ? Number(getComputedStyle(layer).zIndex || 0) : 0,
                        fbTitleVal: titleEl?.value || '',
                    };
                })()""", "returnByValue": True}))["result"]["value"]
                assert (
                    c2["modalStillOpen"]
                    and c2["modalInert"]
                    and c2["modalVal"] == "wip setting value"
                    and c2["fbOpen"]
                    and not c2["fbInert"]
                    and not c2["appInert"]
                    and c2["layerZ"] >= 95
                    and c2["fbTitleVal"] == "Bug while modal open"
                ), c2

                # Press Escape while Feedback is stacked over document.body ImpPopup -> closes Feedback ONLY!
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
                await asyncio.sleep(0.25)
                c2_after = (await call("Runtime.evaluate", {"expression": """(() => {
                    const modal = document.getElementById('test-settings-modal');
                    const modalInp = document.getElementById('test-modal-inp');
                    const res = {
                        fbOpen: Boolean(document.querySelector('[data-fb-modal="1"].is-open')),
                        modalStillOpen: Boolean(modal?.isOpen?.()),
                        modalInert: Boolean(modal?.inert),
                        appInert: Boolean(document.querySelector('.app')?.inert),
                        activeId: document.activeElement?.id || '',
                        modalVal: modalInp?.value || '',
                    };
                    modal?.close();
                    modal?.remove();
                    return res;
                })()""", "returnByValue": True}))["result"]["value"]
                assert (
                    not c2_after["fbOpen"]
                    and c2_after["modalStillOpen"]
                    and not c2_after["modalInert"]
                    and c2_after["appInert"]
                    and c2_after["activeId"] == "test-modal-inp"
                    and c2_after["modalVal"] == "wip setting value"
                ), c2_after

                # Case 3: Command Palette open with active query & menu, then Model Picker (.mp-backdrop) open.
                await call("Runtime.evaluate", {
                    "expression": "window.IMP_SHORTCUTS.openOmni('set')",
                    "awaitPromise": True,
                })
                await asyncio.sleep(0.25)
                await tap_feedback_btn()
                await asyncio.sleep(0.35)
                c3 = (await call("Runtime.evaluate", {"expression": """(() => {
                    const omniOpen = Boolean(window.IMP_SHORTCUTS?.isOmniOpen?.()) && Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu:not([hidden]), .w-omni-backdrop.is-open'));
                    const omniMenuOpen = Boolean(document.querySelector('#floatingLayer [data-widget-kind="omni"] .w-omni-menu:not([hidden])'));
                    const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer, #floatingLayer [data-widget-kind="omni"] imp-composer');
                    const ta = cmp?.querySelector('textarea');
                    const omniVal = (typeof cmp?.value === 'string' ? cmp.value : ta?.value) || '';
                    const fbOpen = Boolean(document.querySelector('[data-fb-modal="1"].is-open'));
                    return { omniOpen, omniMenuOpen, omniVal, fbOpen };
                })()""", "returnByValue": True}))["result"]["value"]
                assert c3["fbOpen"] and c3["omniOpen"] and c3["omniMenuOpen"] and c3["omniVal"] == "set", c3
                await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        document.querySelector('[data-fb-close="1"]')?.click();
                        document.querySelector('.w-omni-close')?.click();
                        await window.IMP_SHORTCUTS.closeOmni();
                        const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer');
                        if (cmp) cmp.value = '';
                    })()""",
                    "awaitPromise": True,
                })
                await asyncio.sleep(0.25)

                await call("Runtime.evaluate", {"expression": """(() => {
                    window.IMP_MODEL_PICKER?.open?.({
                        current: 'gemini-2.5-pro',
                        choices: [{ slug: 'gemini-2.5-pro', label: 'Gemini 2.5 Pro', provider: 'google', tier: 'pro' }],
                    });
                })()"""})
                await asyncio.sleep(0.25)
                await tap_feedback_btn()
                await asyncio.sleep(0.35)
                c4 = (await call("Runtime.evaluate", {"expression": """(() => {
                    const mpOpen = Boolean(document.querySelector('.mp-backdrop.is-open'));
                    const fbOpen = Boolean(document.querySelector('[data-fb-modal="1"].is-open'));
                    const veilZ = Number(getComputedStyle(document.querySelector('[data-fb-modal="1"]')).zIndex || 0);
                    return { mpOpen, fbOpen, veilZ };
                })()""", "returnByValue": True}))["result"]["value"]
                assert c4["fbOpen"] and c4["mpOpen"] and c4["veilZ"] >= 95, c4
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
                await asyncio.sleep(0.25)
                c4_after = (await call("Runtime.evaluate", {"expression": """(() => {
                    const mpOpen = Boolean(document.querySelector('.mp-backdrop.is-open'));
                    const fbOpen = Boolean(document.querySelector('[data-fb-modal="1"].is-open'));
                    window.IMP_MODEL_PICKER?.close?.();
                    return { mpOpen, fbOpen };
                })()""", "returnByValue": True}))["result"]["value"]
                assert (not c4_after["fbOpen"]) and c4_after["mpOpen"], c4_after
                await asyncio.sleep(0.2)

                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP non-destructive feedback tap test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn feedback_modal_submit_smooth_exit_no_pop_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let cap_out = dir.path().join("captured.json");
    let cap_script = dir.path().join("capture.py");
    std::fs::write(
        &cap_script,
        format!(
            r#"#!/usr/bin/env python3
import json, sys, time
raw = sys.stdin.read()
time.sleep(0.15)
with open({:?}, "a") as f:
    f.write(raw.strip() + "\n")
print(json.dumps({{"ok": True, "posted": True}}))
"#,
            cap_out.to_string_lossy()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&cap_script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cfg_p = dir.path().join("config.toml");
    std::fs::write(
        &cfg_p,
        format!(
            "[ui]\ndeveloper_mode = true\n[ui.feedback]\nscript = {:?}\n",
            cap_script.to_string_lossy()
        ),
    )
    .unwrap();

    let u = Ui::start_cfg("feedback_modal_no_pop_cdp.db", move |c| c.with_config_path(&cfg_p)).await;

    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1920,1080", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "chrome did not expose DevTools URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        target = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(target, max_size=16 * 1024 * 1024) as ws:
                seq = 0
                errs = []
                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    cid = seq
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 1920, "height": 2092, "deviceScaleFactor": 1, "mobile": False
                })
                await call("Runtime.evaluate", {"expression": "window.__preReload = true; localStorage.clear();"})
                await call("Page.reload", {"ignoreCache": True})

                ready = False
                for _ in range(60):
                    try:
                        ready = (await call("Runtime.evaluate", {
                            "expression": "Boolean(!window.__preReload && document.querySelector('header [data-feedback-btn=\"1\"]') && window.IMP_FEEDBACK && window.IMP?.toast)",
                            "returnByValue": True,
                        })).get("result", {}).get("value")
                    except AssertionError as exc:
                        if "-32000" not in str(exc):
                            raise
                        ready = False
                    if ready:
                        break
                    await asyncio.sleep(0.1)
                assert ready

                async def submit_and_trace(label, expand_shot=False, theme="dark"):
                    await call("Runtime.evaluate", {
                        "expression": f"""(() => {{
                          localStorage.setItem('imp_theme', {json.dumps(theme)});
                          document.documentElement.dataset.theme = {json.dumps(theme)};
                          document.querySelector('header [data-feedback-btn="1"]').click();
                        }})()""",
                    })
                    await asyncio.sleep(0.32)
                    if expand_shot:
                        await call("Runtime.evaluate", {
                            "expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]')?.click()",
                        })
                        await asyncio.sleep(0.25)

                    trace = (await call("Runtime.evaluate", {
                        "expression": f"""(async () => {{
                          const titleEl = document.querySelector('[data-fb-title="1"]');
                          const bodyEl = document.querySelector('[data-fb-body="1"]');
                          titleEl.value = {json.dumps(label)};
                          titleEl.dispatchEvent(new Event('input', {{ bubbles: true }}));
                          bodyEl.value = 'Line 1\\nLine 2\\nLine 3';
                          bodyEl.dispatchEvent(new Event('input', {{ bubbles: true }}));
                          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

                          const veil = document.querySelector('.w-fb-veil');
                          const sheet = document.querySelector('.w-fb-sheet');
                          const shotBox = document.querySelector('.w-fb-shot-box');
                          const floatRoot = document.querySelector('.w-fb-float-root');
                          const layer = document.getElementById('floatingLayer');
                          const before = {{
                            offsetW: sheet.offsetWidth,
                            offsetH: sheet.offsetHeight,
                            shotExpanded: shotBox?.dataset.fbShotExpanded || '',
                            opacity: parseFloat(getComputedStyle(sheet).opacity),
                            transform: getComputedStyle(sheet).transform,
                          }};

                          const samples = [];
                          const start = performance.now();
                          let done = false;
                          const sample = (phase) => {{
                            const curShot = document.querySelector('.w-fb-shot-box');
                            const csSheet = getComputedStyle(sheet);
                            const csVeil = getComputedStyle(veil);
                            samples.push({{
                              phase,
                              dt: Math.round((performance.now() - start) * 10) / 10,
                              hidden: veil.hasAttribute('hidden'),
                              isOpen: veil.classList.contains('is-open'),
                              isLeaving: veil.classList.contains('is-leaving'),
                              offsetW: sheet.offsetWidth,
                              offsetH: sheet.offsetHeight,
                              rectW: Math.round(sheet.getBoundingClientRect().width * 100) / 100,
                              rectH: Math.round(sheet.getBoundingClientRect().height * 100) / 100,
                              shotExpanded: curShot?.dataset.fbShotExpanded || '',
                              sheetOpacity: Math.round(parseFloat(csSheet.opacity) * 1000) / 1000,
                              veilOpacity: Math.round(parseFloat(csVeil.opacity) * 1000) / 1000,
                              sheetTransform: csSheet.transform,
                              floatRootZ: floatRoot ? Number(getComputedStyle(floatRoot).zIndex || 0) : 0,
                              layerZ: layer ? Number(getComputedStyle(layer).zIndex || 0) : 0,
                              animCount: sheet.getAnimations().length + veil.getAnimations().length,
                            }});
                          }};

                          const submitBtn = document.querySelector('[data-fb-submit="1"]');
                          submitBtn.click();
                          const openImmediately = window.IMP_FEEDBACK.isOpen();
                          sample('sync');

                          await new Promise((resolve) => {{
                            const tick = () => {{
                              sample('raf');
                              if ((veil.hasAttribute('hidden') && samples.length > 2) || performance.now() - start > 500) {{
                                if (!done) {{
                                  done = true;
                                  resolve();
                                }}
                                return;
                              }}
                              requestAnimationFrame(tick);
                            }};
                            requestAnimationFrame(tick);
                          }});

                          return {{ before, openImmediately, samples }};
                        }})()""",
                        "awaitPromise": True,
                        "returnByValue": True,
                    }))["result"]["value"]

                    assert trace["openImmediately"] is False, trace
                    before = trace["before"]
                    samples = trace["samples"]
                    assert before["opacity"] >= 0.99, trace
                    visible_samples = [s for s in samples if not s["hidden"]]
                    assert len(visible_samples) >= 2, f"expected smooth multi-frame exit, got {samples}"
                    for s in visible_samples:
                        assert s["offsetW"] == before["offsetW"], f"modal width popped during exit ({label}): before={before} sample={s}"
                        assert s["offsetH"] == before["offsetH"], f"modal height popped during exit ({label}): before={before} sample={s}"
                        assert s["shotExpanded"] == before["shotExpanded"], f"shotExpanded flipped during exit ({label}): before={before} sample={s}"
                        assert s["layerZ"] >= 95 and s["floatRootZ"] >= 95, f"floating layer z-index dropped mid-exit ({label}): {s}"
                    # Monotonic opacity exit (no rebound/flash back upward).
                    opacities = [s["sheetOpacity"] for s in visible_samples]
                    for a, b in zip(opacities, opacities[1:]):
                        assert b <= a + 0.02, f"non-monotonic sheet opacity rebound ({label}): {opacities} samples={visible_samples}"
                    # Intermediate opacity frame exists (smooth animation, not instant snap or 1->0 jump).
                    assert any(0.02 < s["sheetOpacity"] < 0.98 for s in visible_samples), f"expected intermediate fade frames ({label}): {visible_samples}"
                    last = samples[-1]
                    assert last["hidden"] is True and last["isLeaving"] is False, f"expected clean hidden settle ({label}): {last}"
                    await asyncio.sleep(0.25)

                await submit_and_trace("Collapsed dark no pop", expand_shot=False, theme="dark")
                await submit_and_trace("Expanded light no pop", expand_shot=True, theme="light")

                # Reopening after deferred reset must have a clean fresh form (empty title/body, collapsed shot).
                await call("Runtime.evaluate", {"expression": "document.querySelector('header [data-feedback-btn=\"1\"]').click()"})
                await asyncio.sleep(0.25)
                reopened = (await call("Runtime.evaluate", {
                    "expression": """(() => ({
                      open: window.IMP_FEEDBACK.isOpen(),
                      title: document.querySelector('[data-fb-title="1"]')?.value || '',
                      body: document.querySelector('[data-fb-body="1"]')?.value || '',
                      shotExpanded: document.querySelector('.w-fb-shot-box')?.dataset.fbShotExpanded || '',
                      submitDisabled: Boolean(document.querySelector('[data-fb-submit="1"]')?.disabled),
                    }))()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert reopened == {
                    "open": True,
                    "title": "",
                    "body": "",
                    "shotExpanded": "0",
                    "submitDisabled": True,
                }, reopened

                # Reduced motion: closes cleanly with zero layout pop and hides promptly.
                await call("Emulation.setEmulatedMedia", {
                    "features": [{"name": "prefers-reduced-motion", "value": "reduce"}]
                })
                await asyncio.sleep(0.05)
                rm = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                      const titleEl = document.querySelector('[data-fb-title="1"]');
                      titleEl.value = 'Reduced motion submit';
                      titleEl.dispatchEvent(new Event('input', { bubbles: true }));
                      const sheet = document.querySelector('.w-fb-sheet');
                      const veil = document.querySelector('.w-fb-veil');
                      const beforeW = sheet.offsetWidth;
                      const beforeH = sheet.offsetHeight;
                      document.querySelector('[data-fb-submit="1"]').click();
                      const openImmediately = window.IMP_FEEDBACK.isOpen();
                      const shotExpandedSync = document.querySelector('.w-fb-shot-box')?.dataset.fbShotExpanded || '';
                      await veil.waitForClose();
                      return {
                        openImmediately,
                        shotExpandedSync,
                        hiddenAfterClose: veil.hasAttribute('hidden'),
                        displayAfterClose: getComputedStyle(veil).display,
                        beforeW,
                        beforeH,
                      };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert rm["openImmediately"] is False, rm
                assert rm["shotExpandedSync"] == "0", rm
                assert rm["hiddenAfterClose"] is True and rm["displayAfterClose"] == "none", rm
                assert rm["beforeW"] == 720 and rm["beforeH"] > 200, rm
                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP feedback-modal no-pop regression test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn feedback_modal_compose_triage_pill_contrast_light_and_dark_cdp() {
    let u = Ui::start_cfg("feedback_modal_contrast_cdp.db", |c| c).await;
    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1280,860", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "chrome did not expose DevTools URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        target = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(target, max_size=16 * 1024 * 1024) as ws:
                seq = 0
                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    rid = seq
                    await ws.send(json.dumps({"id": rid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == rid:
                            return msg.get("result", {})
                async def ev(expr):
                    return (await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True}))["result"].get("value")

                await call("Page.enable")
                await call("Runtime.enable")
                for _ in range(100):
                    if await ev("Boolean(window.IMP_FEEDBACK && window.IMP_FEEDBACK.open)"):
                        break
                    await asyncio.sleep(0.05)

                await ev("window.IMP_FEEDBACK.open()")
                for _ in range(100):
                    if await ev("Boolean(document.querySelector('.w-fb-veil.is-open .w-fb-mode-switch'))"):
                        break
                    await asyncio.sleep(0.05)

                default_hidden = await ev("""(() => {
                  const sw = document.querySelector('.w-fb-veil.is-open .w-fb-mode-switch');
                  return Boolean(sw && sw.hasAttribute('hidden') && getComputedStyle(sw).display === 'none');
                })()""")
                assert default_hidden, "default Send Feedback modal must hide Compose/Triage switch"
                await ev("window.IMP_FEEDBACK.close()")
                await asyncio.sleep(0.1)

                # Verify opt-in createFeedbackModal({ renderTriage }) retains readable Light/Dark contrast
                # and standalone Feedback Triage search input keeps an opaque surface background.
                await ev("""(() => {
                  const m = window.IMP_COMPONENTS.createFeedbackModal({
                    autoCapture: false,
                    renderTriage: (host) => {
                      const inp = document.createElement('input');
                      inp.className = 'w-fb-triage-search';
                      host.appendChild(inp);
                      return () => {};
                    },
                  });
                  m.id = 'test-optin-triage-modal';
                  document.body.appendChild(m);
                  m.open();
                })()""")
                for _ in range(100):
                    if await ev("Boolean(document.querySelector('#test-optin-triage-modal .w-fb-mode-btn.is-active'))"):
                        break
                    await asyncio.sleep(0.05)

                res = await ev("""(async () => {
                  const toRgba = (cssColor) => {
                    const c = document.createElement('canvas');
                    c.width = 1; c.height = 1;
                    const ctx = c.getContext('2d');
                    ctx.clearRect(0, 0, 1, 1);
                    ctx.fillStyle = cssColor;
                    ctx.fillRect(0, 0, 1, 1);
                    return Array.from(ctx.getImageData(0, 0, 1, 1).data);
                  };
                  const lum = ([r, g, b]) => {
                    const lin = [r, g, b].map((v) => {
                      const s = v / 255;
                      return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
                    });
                    return 0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2];
                  };
                  const ratio = (c1, c2) => {
                    const l1 = lum(c1), l2 = lum(c2);
                    return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
                  };
                  const root = document.querySelector('#test-optin-triage-modal');
                  const out = {};
                  for (const theme of ['light', 'dark']) {
                    document.documentElement.setAttribute('data-theme', theme);
                    await new Promise((r) => setTimeout(r, 80));
                    const composeBtn = root.querySelector('.w-fb-mode-btn[data-fb-mode="compose"]');
                    const triageBtn = root.querySelector('.w-fb-mode-btn[data-fb-mode="triage"]');
                    const sw = root.querySelector('.w-fb-mode-switch');
                    composeBtn.click();
                    await new Promise((r) => setTimeout(r, 40));
                    const ca = getComputedStyle(composeBtn);
                    const ci = getComputedStyle(triageBtn);
                    const cs = getComputedStyle(sw);
                    const composeActiveContrast = ratio(toRgba(ca.color), toRgba(ca.backgroundColor));
                    const triageInactiveContrast = ratio(toRgba(ci.color), toRgba(cs.backgroundColor));
                    triageBtn.click();
                    await new Promise((r) => setTimeout(r, 120));
                    const ta = getComputedStyle(triageBtn);
                    const triageActiveContrast = ratio(toRgba(ta.color), toRgba(ta.backgroundColor));
                    const searchEl = root.querySelector('.w-fb-triage-search');
                    const searchBgAlpha = searchEl ? toRgba(getComputedStyle(searchEl).backgroundColor)[3] : 0;
                    out[theme] = {
                      composeActiveContrast: Number(composeActiveContrast.toFixed(2)),
                      triageActiveContrast: Number(triageActiveContrast.toFixed(2)),
                      triageInactiveContrast: Number(triageInactiveContrast.toFixed(2)),
                      searchBgAlpha,
                    };
                  }
                  return out;
                })()""")
                for theme in ("light", "dark"):
                    m = res[theme]
                    assert m["composeActiveContrast"] >= 4.5, f"{theme} compose active contrast too low: {res}"
                    assert m["triageActiveContrast"] >= 4.5, f"{theme} triage active contrast too low: {res}"
                    assert m["triageInactiveContrast"] >= 3.0, f"{theme} triage inactive contrast too low: {res}"
                    assert m["searchBgAlpha"] == 255, f"{theme} triage search bg must be opaque surface: {res}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP feedback-modal pill contrast test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn feedback_modal_always_on_top_of_impromptu_info_and_all_overlays_cdp() {
    if !require_chrome_or_skip("feedback_modal_test") {
        return;
    }
    let u = Ui::start_cfg("feedback_top_layer_cdp.db", |c| c).await;
    let shot_dir = std::env::var("IMP_DUMP_FEEDBACK_SHOT_DIR").unwrap_or_default();
    let py = r#"
import asyncio, base64, json, os, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
shot_dir = sys.argv[2] if len(sys.argv) > 2 else ""
tmp_root = os.environ.get("SWARM_TMP_ROOT") or None
if tmp_root:
    os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=443,511", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not expose DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        target = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(target, max_size=16 * 1024 * 1024) as ws:
                seq = 0
                errs = []
                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    cid = seq
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg.get("result", {})
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                async def ev(expr):
                    return (await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True}))["result"].get("value")

                await call("Page.enable")
                await call("Runtime.enable")

                async def save_shot(name):
                    if not shot_dir:
                        return
                    os.makedirs(shot_dir, exist_ok=True)
                    res = await call("Page.captureScreenshot", {"format": "png"})
                    with open(os.path.join(shot_dir, name), "wb") as f:
                        f.write(base64.b64decode(res["data"]))

                for vp_name, w, h, mobile in [("mobile", 443, 511, True), ("desktop", 1280, 860, False)]:
                    await call("Emulation.setDeviceMetricsOverride", {
                        "width": w, "height": h, "deviceScaleFactor": 2, "mobile": mobile
                    })
                    for _ in range(80):
                        ready = await ev("""Boolean(
                            window.IMP && window.IMP_FEEDBACK && window.IMP_COMPONENTS && window.IMP_SHORTCUTS
                            && document.querySelector('header .w-info-btn, header button[aria-label="Impromptu Info"]')
                            && document.querySelector('header button[data-action="mobile-feedback"], header [data-feedback-btn="1"]')
                        )""")
                        if ready:
                            break
                        await asyncio.sleep(0.1)
                    assert ready, f"UI did not mount on {vp_name}"

                    # 1. Open real Impromptu Info modal from top-right (i) button.
                    info_btn = await ev("""(() => {
                        const b = document.querySelector('header .w-info-btn, header button[aria-label="Impromptu Info"]');
                        if (!b) return null;
                        const r = b.getBoundingClientRect();
                        return { x: r.left + r.width / 2, y: r.top + r.height / 2, w: r.width, h: r.height };
                    })()""")
                    assert info_btn and info_btn["w"] > 0 and info_btn["h"] > 0, info_btn
                    await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": info_btn["x"], "y": info_btn["y"], "button": "left", "clickCount": 1})
                    await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": info_btn["x"], "y": info_btn["y"], "button": "left", "clickCount": 1})
                    for _ in range(50):
                        if await ev("Boolean(document.querySelector('.w-update-popup.is-open'))"):
                            break
                        await asyncio.sleep(0.05)
                    assert await ev("Boolean(document.querySelector('.w-update-popup.is-open'))"), f"Impromptu Info failed to open on {vp_name}"

                    # 2. Tap Feedback header trigger while Impromptu Info is open.
                    fb_btn = await ev("""(() => {
                        const b = document.querySelector('header button[data-action="mobile-feedback"], header [data-feedback-btn="1"]');
                        if (!b) return null;
                        const r = b.getBoundingClientRect();
                        return { x: r.left + r.width / 2, y: r.top + r.height / 2, w: r.width, h: r.height };
                    })()""")
                    assert fb_btn and fb_btn["w"] > 0 and fb_btn["h"] > 0, fb_btn
                    await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": fb_btn["x"], "y": fb_btn["y"], "button": "left", "clickCount": 1})
                    await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": fb_btn["x"], "y": fb_btn["y"], "button": "left", "clickCount": 1})
                    for _ in range(50):
                        if await ev("Boolean(document.querySelector('.w-fb-veil.is-open') && document.querySelector('.w-fb-sheet'))"):
                            break
                        await asyncio.sleep(0.05)
                    await asyncio.sleep(0.28)

                    # Trigger a toast while Feedback is open over Impromptu Info.
                    await ev("window.IMP.toast('Feedback top-layer toast', 'info', 4000)")
                    await asyncio.sleep(0.12)

                    stacked = await ev("""(() => {
                        const info = document.querySelector('.w-update-popup.is-open');
                        const veil = document.querySelector('.w-fb-veil.is-open');
                        const sheet = veil?.querySelector('.w-fb-sheet');
                        const layer = document.getElementById('floatingLayer');
                        const floatRoot = document.querySelector('.w-fb-float-root');
                        const toastHost = document.querySelector('#floatingLayer [data-widget-kind="toast"]');
                        const toastEl = toastHost?.querySelector('.imp-toast');
                        if (!info || !veil || !sheet) return { ok: false, reason: 'missing elements' };
                        const sr = sheet.getBoundingClientRect();
                        const centerHit = document.elementFromPoint(sr.left + sr.width / 2, sr.top + sr.height / 2);
                        const cornerHit = document.elementFromPoint(4, Math.max(4, window.innerHeight - 4));
                        const tr = toastEl ? toastEl.getBoundingClientRect() : null;
                        const toastHit = tr ? document.elementFromPoint(tr.left + tr.width / 2, tr.top + tr.height / 2) : null;
                        return {
                            ok: true,
                            veilPopoverOpen: veil.matches(':popover-open'),
                            veilZ: Number(getComputedStyle(veil).zIndex || 0),
                            layerZ: layer ? Number(getComputedStyle(layer).zIndex || 0) : 0,
                            floatRootZ: floatRoot ? Number(getComputedStyle(floatRoot).zIndex || 0) : 0,
                            infoInert: Boolean(info.inert),
                            veilInert: Boolean(veil.inert || veil.closest('[inert]')),
                            centerInsideSheet: Boolean(centerHit && sheet.contains(centerHit)),
                            centerInsideInfo: Boolean(centerHit && info.contains(centerHit)),
                            cornerOnVeilOrToast: Boolean(cornerHit && (cornerHit === veil || veil.contains(cornerHit) || toastHost?.contains(cornerHit))),
                            toastPopoverOpen: Boolean(toastHost && toastHost.matches(':popover-open')),
                            toastHitInsideToast: Boolean(toastHit && toastEl && (toastHit === toastEl || toastEl.contains(toastHit))),
                            sheetRect: { x: sr.left, y: sr.top, w: sr.width, h: sr.height },
                        };
                    })()""")
                    assert stacked["ok"], stacked
                    assert stacked["veilPopoverOpen"], f"{vp_name}: Feedback veil not in :popover-open top layer: {stacked}"
                    assert stacked["veilZ"] >= 300 and stacked["layerZ"] >= 300 and stacked["floatRootZ"] >= 300, f"{vp_name}: {stacked}"
                    assert stacked["infoInert"] and not stacked["veilInert"], f"{vp_name}: {stacked}"
                    assert stacked["centerInsideSheet"] and not stacked["centerInsideInfo"], f"{vp_name}: Impromptu Info occluded Feedback: {stacked}"
                    assert stacked["cornerOnVeilOrToast"], f"{vp_name}: backdrop corner hit underlying layer: {stacked}"
                    assert stacked["toastPopoverOpen"] and stacked["toastHitInsideToast"], f"{vp_name}: toast occluded by Feedback scrim: {stacked}"

                    await save_shot(f"feedback_over_impromptu_info_{vp_name}.png")

                    # 2b. Remove [data-widget-kind="toast"] while Feedback is open, push a toast so
                    #     ensureFloatingToastHost() lazily recreates it, and verify top-layer promotion.
                    await ev("""(() => {
                        document.querySelector('#floatingLayer [data-widget-kind="toast"]')?.remove();
                        window.IMP.toast('Lazy toast over feedback', 'info', 4000);
                    })()""")
                    await asyncio.sleep(0.12)
                    lazy_toast = await ev("""(() => {
                        const toastHost = document.querySelector('#floatingLayer [data-widget-kind="toast"]');
                        const toastEls = toastHost ? Array.from(toastHost.querySelectorAll('.imp-toast')) : [];
                        const toastEl = toastEls[toastEls.length - 1] || null;
                        const tr = toastEl ? toastEl.getBoundingClientRect() : null;
                        const hit = tr ? document.elementFromPoint(tr.left + tr.width / 2, tr.top + tr.height / 2) : null;
                        return {
                            toastPopoverOpen: Boolean(toastHost && toastHost.matches(':popover-open')),
                            toastHitInsideToast: Boolean(hit && toastEl && (hit === toastEl || toastEl.contains(hit))),
                        };
                    })()""")
                    assert lazy_toast["toastPopoverOpen"] and lazy_toast["toastHitInsideToast"], f"{vp_name}: lazy toast failed top-layer check: {lazy_toast}"

                    # 3. Also stack high-z-index fixed overlays (ModelPicker info popover z=96, fallback drawer z=268,
                    #    and a non-topLayer body ImpPopup opened WHILE Feedback is open).
                    competitors = await ev("""(() => {
                        const C = window.IMP_COMPONENTS;
                        const veil = document.querySelector('.w-fb-veil.is-open');
                        const sheet = veil.querySelector('.w-fb-sheet');

                        const mpPop = document.createElement('div');
                        mpPop.id = 'test-mp-info';
                        mpPop.style.cssText = 'position:fixed;inset:0;z-index:96;background:red;';
                        document.body.appendChild(mpPop);

                        const drawerPop = document.createElement('div');
                        drawerPop.id = 'test-drawer-fallback';
                        drawerPop.style.cssText = 'position:fixed;inset:0;z-index:268;background:blue;';
                        document.body.appendChild(drawerPop);

                        const lateModal = C.createPopup({
                            id: 'test-late-modal',
                            title: 'Late Settings Modal',
                            content: document.createTextNode('Should stay behind Feedback'),
                            open: false,
                        });
                        document.body.appendChild(lateModal);
                        lateModal.open();

                        const sr = sheet.getBoundingClientRect();
                        const hit = document.elementFromPoint(sr.left + sr.width / 2, sr.top + sr.height / 2);
                        const out = {
                            hitInSheet: Boolean(hit && sheet.contains(hit)),
                            lateModalInert: Boolean(lateModal.inert),
                            veilStillOpen: Boolean(veil.classList.contains('is-open')),
                            veilInert: Boolean(veil.inert || veil.closest('[inert]')),
                        };
                        mpPop.remove();
                        drawerPop.remove();
                        lateModal.close();
                        lateModal.remove();
                        return out;
                    })()""")
                    assert competitors["hitInSheet"] and competitors["lateModalInert"] and competitors["veilStillOpen"] and not competitors["veilInert"], f"{vp_name}: {competitors}"

                    # 4. Dismiss Feedback via Escape -> Impromptu Info stays open and becomes interactive again, toast popover demotes cleanly.
                    await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
                    await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
                    await asyncio.sleep(0.3)

                    after_esc = await ev("""(() => {
                        const info = document.querySelector('.w-update-popup.is-open');
                        const card = info?.querySelector('.imp-popup-card');
                        const veil = document.querySelector('.w-fb-veil');
                        const toastHost = document.querySelector('#floatingLayer [data-widget-kind="toast"]');
                        const cr = card ? card.getBoundingClientRect() : null;
                        const hit = cr ? document.elementFromPoint(cr.left + cr.width / 2, cr.top + cr.height / 2) : null;
                        return {
                            fbOpen: Boolean(veil && veil.classList.contains('is-open')),
                            fbPopoverOpen: Boolean(veil && veil.matches(':popover-open')),
                            toastHasPopoverAttr: Boolean(toastHost && toastHost.hasAttribute('popover')),
                            infoOpen: Boolean(info && info.isOpen()),
                            infoInert: Boolean(info && info.inert),
                            infoHitInsideCard: Boolean(hit && card && card.contains(hit)),
                        };
                    })()""")
                    assert not after_esc["fbOpen"] and not after_esc["fbPopoverOpen"], f"{vp_name}: {after_esc}"
                    assert not after_esc["toastHasPopoverAttr"], f"{vp_name}: toast popover attr leaked after close: {after_esc}"
                    assert after_esc["infoOpen"] and not after_esc["infoInert"] and after_esc["infoHitInsideCard"], f"{vp_name}: Impromptu Info not restored: {after_esc}"

                    # 5. Also verify openTriage() popup (host.popup('feedback-triage')) renders in top layer over Impromptu Info!
                    await ev("window.IMP_FEEDBACK.openTriage()")
                    for _ in range(50):
                        if await ev("Boolean(document.querySelector('imp-popup[data-popup-kind=\"feedback-triage\"].is-open'))"):
                            break
                        await asyncio.sleep(0.05)
                    await asyncio.sleep(0.25)
                    triage_check = await ev("""(() => {
                        const info = document.querySelector('.w-update-popup.is-open');
                        const triage = document.querySelector('imp-popup[data-popup-kind="feedback-triage"].is-open');
                        const card = triage?.querySelector('.imp-popup-card');
                        const cr = card ? card.getBoundingClientRect() : null;
                        const hit = cr ? document.elementFromPoint(cr.left + cr.width / 2, cr.top + cr.height / 2) : null;
                        const res = {
                            triagePopoverOpen: Boolean(triage && triage.matches(':popover-open')),
                            infoInert: Boolean(info && info.inert),
                            hitInsideTriage: Boolean(hit && card && card.contains(hit)),
                        };
                        window.IMP_FEEDBACK.close();
                        info?.close();
                        info?.remove();
                        return res;
                    })()""")
                    assert triage_check["triagePopoverOpen"] and triage_check["infoInert"] and triage_check["hitInsideTriage"], f"{vp_name}: {triage_check}"
                    await asyncio.sleep(0.25)

                    # 6. Verify mutating config.topLayer on an already-connected open ImpPopup promotes/demotes cleanly.
                    dyn_toggle = await ev("""(() => {
                        const C = window.IMP_COMPONENTS;
                        const p = C.createPopup({
                            id: 'test-dynamic-toplayer',
                            title: 'Dynamic Top Layer',
                            content: document.createTextNode('body'),
                            open: false,
                            topLayer: false,
                        });
                        document.body.appendChild(p);
                        p.open();
                        const before = {
                            open: p.isOpen(),
                            popoverAttr: p.hasAttribute('popover'),
                            popoverOpen: p.matches(':popover-open'),
                        };
                        p.config = { ...p.config, topLayer: true };
                        const toastHost = document.querySelector('#floatingLayer [data-widget-kind="toast"]');
                        const promoted = {
                            open: p.isOpen(),
                            popoverAttr: p.getAttribute('popover'),
                            popoverOpen: p.matches(':popover-open'),
                            display: getComputedStyle(p).display,
                            toastPromoted: Boolean(toastHost && toastHost.matches(':popover-open')),
                        };
                        p.config = { ...p.config, topLayer: false };
                        const demoted = {
                            open: p.isOpen(),
                            popoverAttr: p.hasAttribute('popover'),
                            popoverOpen: p.matches(':popover-open'),
                            display: getComputedStyle(p).display,
                            toastHasPopoverAttr: Boolean(toastHost && toastHost.hasAttribute('popover')),
                        };
                        p.close();
                        p.remove();
                        return { before, promoted, demoted };
                    })()""")
                    assert dyn_toggle["before"]["open"] and not dyn_toggle["before"]["popoverAttr"] and not dyn_toggle["before"]["popoverOpen"], f"{vp_name}: {dyn_toggle}"
                    assert dyn_toggle["promoted"]["open"] and dyn_toggle["promoted"]["popoverAttr"] == "manual" and dyn_toggle["promoted"]["popoverOpen"] and dyn_toggle["promoted"]["display"] != "none" and dyn_toggle["promoted"]["toastPromoted"], f"{vp_name}: {dyn_toggle}"
                    assert dyn_toggle["demoted"]["open"] and not dyn_toggle["demoted"]["popoverAttr"] and not dyn_toggle["demoted"]["popoverOpen"] and dyn_toggle["demoted"]["display"] != "none" and not dyn_toggle["demoted"]["toastHasPopoverAttr"], f"{vp_name}: {dyn_toggle}"

                assert not errs, f"Unexpected page runtime exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url, &shot_dir]).await {
        assert!(
            out.status.success(),
            "Chrome CDP feedback top-layer test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}
