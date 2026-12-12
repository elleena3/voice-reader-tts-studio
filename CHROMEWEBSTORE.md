# Chrome Web Store listing — Voice Reader TTS Studio

**Version:** 1.0.0 · **Last updated:** 2026-12-12

## Summary (max 132 chars)
Read selected text or whole web pages aloud with your choice of voice, speed and pitch.

## Description
Voice Reader TTS Studio reads text aloud so you can listen instead of read.

- Open the side panel and paste any text, or load the selection or the whole page you are viewing.
- Right-click selected text and choose "Read selection aloud".
- Pick a voice, and adjust speed, pitch and volume. Your choices are remembered.
- Play, pause, stop, and skip between sentences. The sentence being read is highlighted.

Your text is read using the voices already installed in your browser. Nothing you read is sent to us.

## Permissions justification
| Permission | Why |
|---|---|
| `sidePanel` | Shows the reader controls in Chrome's side panel when the toolbar icon is clicked. |
| `storage` | Saves voice, speed, pitch and volume; holds a selected text briefly between the right-click menu and the side panel. |
| `contextMenus` | Adds the "Read selection aloud" right-click item for selected text. |
| `scripting` | Reads the selected text or the visible text of the current tab, only when the user presses "Use selection" or "Use whole page". |
| `tabs` | Finds the tab the user is currently viewing so the buttons above act on it. |
| Host access `<all_urls>` | The user can press "Use selection" or "Use whole page" on any site. Page text is read only on that click, is not stored, and never leaves the browser. A side-panel button cannot use `activeTab`, so broad host access is required. |

## Privacy & data use
- Collects no personal data, runs no analytics, makes no network requests.
- Voice settings are stored with Chrome sync storage; page text is processed locally and not saved.
- Single purpose: read text aloud.
- Privacy policy URL: **TODO — host a page stating the above before submitting.**

## Assets still needed
- At least one 1280×800 screenshot of the side panel.
- 440×280 small promo tile (optional but recommended).

## Version history
- 1.0.0 (2026-12-12): Initial release.
