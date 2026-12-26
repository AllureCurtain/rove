// The canvas has no semantic descendants. Keep the actual IME textarea and
// forward native button activation to the same GPUI commands as pointer input.
const controls = document.getElementById('controls');
const history = document.getElementById('history');
const additions = document.getElementById('additions');
const playback = document.getElementById('playback');
const announcement = document.getElementById('announcement');

export function install(dispatch) {
  const editor = document.querySelector('body > textarea');
  editor.setAttribute('aria-label', '输入草稿');
  editor.setAttribute('aria-multiline', 'false');
  // Let the browser own the tab order, including browser chrome at both ends.
  editor.addEventListener('keydown', event => {
    if (event.key === 'Tab' && !event.isComposing) event.stopImmediatePropagation();
  }, true);
  editor.addEventListener('focus', () => {
    // The platform may focus its IME element during a window update.
    queueMicrotask(() => {
      if (document.activeElement === editor) dispatch('draft');
    });
  });
  for (const button of controls.querySelectorAll('button')) {
    button.onfocus = () => dispatch(`focus-${button.id}`);
    button.onclick = () => dispatch(button.id);
  }
  controls.hidden = false;
}

export function showAction(action) {
  if (playback.textContent === action) return;
  playback.textContent = action;
  announcement.textContent = { 暂停: '正在回放', 继续: '已暂停', 重新回放: '回放完成' }[action] ?? '';
}

export function restore(text, question) {
  const item = document.createElement('p');
  item.textContent = question ? `用户提问　${text}` : text;
  history.append(item);
}

export function append(text) {
  const item = document.createElement('p');
  item.textContent = text;
  additions.append(item);
}

export function restart() {
  additions.replaceChildren();
}
