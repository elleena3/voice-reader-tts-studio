// Side panel: speech runs here because the panel stays open (speechSynthesis
// does not exist in service workers and stops when a popup closes).

const $ = (id) => document.getElementById(id);
const el = {
  text: $('text'), voice: $('voice'), rate: $('rate'), pitch: $('pitch'), volume: $('volume'),
  rateOut: $('rate-out'), pitchOut: $('pitch-out'), volumeOut: $('volume-out'),
  play: $('play'), pause: $('pause'), stop: $('stop'), prev: $('prev'), next: $('next'),
  status: $('status'), list: $('sentences'),
  getSelection: $('get-selection'), getPage: $('get-page'), clear: $('clear')
};

let sentences = [];
let index = 0;
let token = 0; // bumped on every stop/restart so stale utterance events are ignored
let state = 'idle'; // idle | playing | paused

function setStatus(msg) { el.status.textContent = msg; }

function splitSentences(text) {
  const clean = text.replace(/\s+/g, ' ').trim();
  if (!clean) return [];
  const parts = typeof Intl.Segmenter === 'function'
    ? Array.from(new Intl.Segmenter(undefined, { granularity: 'sentence' }).segment(clean), (s) => s.segment)
    : clean.match(/[^.!?]+[.!?]*\s*/g) || [clean];
  // Keep chunks short: Chrome cuts off very long utterances.
  const out = [];
  for (const part of parts) {
    let p = part.trim();
    while (p.length > 220) {
      let cut = p.lastIndexOf(' ', 220);
      if (cut < 100) cut = 220;
      out.push(p.slice(0, cut).trim());
      p = p.slice(cut).trim();
    }
    if (p) out.push(p);
  }
  return out;
}

function renderSentences() {
  el.list.replaceChildren(...sentences.map((s) => {
    const li = document.createElement('li');
    li.textContent = s;
    return li;
  }));
}

function highlight() {
  Array.from(el.list.children).forEach((li, i) => {
    if (i === index && state !== 'idle') {
      li.setAttribute('aria-current', 'true');
      li.scrollIntoView({ block: 'nearest' });
    } else {
      li.removeAttribute('aria-current');
    }
  });
}

function updateControls() {
  el.play.textContent = state === 'paused' ? 'Resume' : 'Play';
  el.play.disabled = state === 'playing';
  el.pause.disabled = state !== 'playing';
  el.stop.disabled = state === 'idle';
  el.prev.disabled = state === 'idle';
  el.next.disabled = state === 'idle';
}

function selectedVoice() {
  return speechSynthesis.getVoices().find((v) => v.voiceURI === el.voice.value) || null;
}

function speakCurrent() {
  const myToken = token;
  if (index >= sentences.length) { finish('Finished reading.'); return; }
  const u = new SpeechSynthesisUtterance(sentences[index]);
  const voice = selectedVoice();
  if (voice) { u.voice = voice; u.lang = voice.lang; }
  u.rate = Number(el.rate.value);
  u.pitch = Number(el.pitch.value);
  u.volume = Number(el.volume.value);
  u.onend = () => {
    if (myToken !== token) return;
    index += 1;
    speakCurrent();
  };
  u.onerror = (e) => {
    if (myToken !== token || e.error === 'interrupted' || e.error === 'canceled') return;
    finish(`Speech error: ${e.error}`);
  };
  highlight();
  setStatus(`Reading sentence ${index + 1} of ${sentences.length}.`);
  speechSynthesis.speak(u);
}

function finish(msg) {
  token += 1;
  speechSynthesis.cancel();
  state = 'idle';
  index = 0;
  updateControls();
  highlight();
  setStatus(msg);
}

function start() {
  if (state === 'paused') {
    speechSynthesis.resume();
    state = 'playing';
    updateControls();
    setStatus(`Reading sentence ${index + 1} of ${sentences.length}.`);
    return;
  }
  sentences = splitSentences(el.text.value);
  if (!sentences.length) { setStatus('There is no text to read. Paste some text or use the page.'); return; }
  renderSentences();
  token += 1;
  speechSynthesis.cancel();
  index = 0;
  state = 'playing';
  updateControls();
  speakCurrent();
}

function jump(delta) {
  if (state === 'idle') return;
  token += 1;
  speechSynthesis.cancel();
  index = Math.min(Math.max(index + delta, 0), sentences.length - 1);
  state = 'playing';
  updateControls();
  speakCurrent();
}

// ----- voices -----
async function populateVoices() {
  const voices = speechSynthesis.getVoices();
  if (!voices.length) { setStatus('Loading voices…'); return; }
  const { voiceURI } = await chrome.storage.sync.get('voiceURI');
  const current = el.voice.value || voiceURI;
  el.voice.replaceChildren(...voices.map((v) => {
    const o = document.createElement('option');
    o.value = v.voiceURI;
    o.textContent = `${v.name} (${v.lang})${v.default ? ' — default' : ''}`;
    return o;
  }));
  if (current && voices.some((v) => v.voiceURI === current)) el.voice.value = current;
  if (el.status.textContent === 'Loading voices…') setStatus('Ready.');
}

// ----- settings -----
function showOutputs() {
  el.rateOut.textContent = `${Number(el.rate.value).toFixed(1)}×`;
  el.pitchOut.textContent = Number(el.pitch.value).toFixed(1);
  el.volumeOut.textContent = `${Math.round(el.volume.value * 100)}%`;
}

async function loadSettings() {
  const s = await chrome.storage.sync.get({ rate: 1, pitch: 1, volume: 1 });
  el.rate.value = s.rate; el.pitch.value = s.pitch; el.volume.value = s.volume;
  showOutputs();
}

async function saveSettings() {
  showOutputs();
  try {
    await chrome.storage.sync.set({
      rate: Number(el.rate.value), pitch: Number(el.pitch.value),
      volume: Number(el.volume.value), voiceURI: el.voice.value
    });
  } catch (err) { console.error('Could not save settings:', err); }
}

// ----- getting text from the page -----
async function pageText(selectionOnly) {
  try {
    const [tab] = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
    if (!tab) throw new Error('No active tab.');
    const [res] = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      func: (selOnly) => {
        const sel = String(getSelection());
        if (sel.trim() || selOnly) return sel;
        const root = document.querySelector('article, main') || document.body;
        return root.innerText;
      },
      args: [selectionOnly]
    });
    const text = (res && res.result || '').trim();
    if (!text) { setStatus(selectionOnly ? 'Nothing is selected on the page.' : 'No readable text found on this page.'); return; }
    el.text.value = text;
    setStatus(`Loaded ${text.length} characters. Press Play.`);
    el.play.focus();
  } catch (err) {
    setStatus('Cannot read this page. Browser pages and the Chrome Web Store are blocked; try another tab.');
    console.warn(err);
  }
}

async function takePending() {
  const { pendingText } = await chrome.storage.session.get('pendingText');
  if (!pendingText) return;
  await chrome.storage.session.remove('pendingText');
  await chrome.action.setBadgeText({ text: '' });
  el.text.value = pendingText;
  setStatus('Selection loaded. Press Play.');
  el.play.focus();
}

// ----- wiring -----
el.play.addEventListener('click', start);
el.pause.addEventListener('click', () => {
  speechSynthesis.pause(); state = 'paused'; updateControls(); setStatus('Paused.');
});
el.stop.addEventListener('click', () => finish('Stopped.'));
el.prev.addEventListener('click', () => jump(-1));
el.next.addEventListener('click', () => jump(1));
el.clear.addEventListener('click', () => { finish('Cleared.'); el.text.value = ''; sentences = []; renderSentences(); el.text.focus(); });
el.getSelection.addEventListener('click', () => pageText(true));
el.getPage.addEventListener('click', () => pageText(false));
for (const input of [el.rate, el.pitch, el.volume, el.voice]) input.addEventListener('change', saveSettings);
for (const input of [el.rate, el.pitch, el.volume]) input.addEventListener('input', showOutputs);
speechSynthesis.addEventListener('voiceschanged', populateVoices);
chrome.storage.session.onChanged.addListener((changes) => { if (changes.pendingText) takePending(); });
window.addEventListener('pagehide', () => speechSynthesis.cancel());

(async () => {
  try {
    await loadSettings();
    await populateVoices();
    await takePending();
  } catch (err) { console.error(err); setStatus('Could not load saved settings.'); }
  updateControls();
})();
