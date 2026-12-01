<script lang="ts">
  // 投屏悬浮按键条（独立窗口，见 `keybar.html`）。
  //
  // 移动按钮复用 `window_drag`：按下时开始、按帧移动、松开结束并保存位置；
  // 三个按键按下去立即给视觉反馈、把按键排进队列逐个发送（避免连点时堆一串
  // adb 进程）、失败时把出错的按钮标红并在 tooltip 里给出原因。
  import { onDestroy } from 'svelte';
  import { Move, Power, Volume1, Volume2 } from 'lucide-svelte';
  import {
    beginFloatingDrag,
    endWindowDrag,
    moveWindowDrag,
    pressFloatingKey,
    type FloatingKey,
  } from '../lib/api';
  import { t } from '../lib/i18n';
  import { errorText } from '../lib/message';

  /** 按压反馈的保留时长：只负责“这一下按到了”，不等待 adb 返回。 */
  const FLASH_MS = 150;
  /** 失败提示保留时长；这期间按钮的 tooltip 换成具体原因。 */
  const ERROR_MS = 4000;

  /** 悬浮条上的可操作项：三个按键 + 移动手柄。 */
  type BarAction = FloatingKey | 'move';

  let pressed: BarAction | null = null;
  let failed: BarAction | null = null;
  let errorMessage = '';
  let flashTimer: ReturnType<typeof setTimeout> | undefined;
  let errorTimer: ReturnType<typeof setTimeout> | undefined;

  // 串行发送：一次按键对应一次 adb 调用，连点时排队而不是并发拉起多个 adb。
  let chain: Promise<void> = Promise.resolve();

  // ── 拖动投屏窗口 ──
  // 移动复用 `window_drag` 的后端命令；这里只把指针生命周期翻译成
  // 「开始 → 逐帧移动 → 结束并保存」，坐标全部由后端按系统光标计算。
  let dragPointer = -1;
  /** begin 已成功、后端正在按光标移动窗口。 */
  let dragActive = false;
  let dragFrame = 0;
  let dragButton: HTMLElement | null = null;

  function flash(action: BarAction): void {
    pressed = action;
    clearTimeout(flashTimer);
    flashTimer = setTimeout(() => {
      if (pressed === action) pressed = null;
    }, FLASH_MS);
  }

  function press(key: FloatingKey): void {
    flash(key);
    // 末尾的 catch 兜住 send 自身意外抛出的情况，保证队列不会被一次失败卡死。
    chain = chain.then(() => send(key)).catch(() => {});
  }

  function markFailed(action: BarAction, e: unknown): void {
    failed = action;
    errorMessage = errorText(e);
    clearTimeout(errorTimer);
    errorTimer = setTimeout(() => {
      if (failed === action) {
        failed = null;
        errorMessage = '';
      }
    }, ERROR_MS);
  }

  async function send(key: FloatingKey): Promise<void> {
    try {
      await pressFloatingKey(key);
    } catch (e) {
      markFailed(key, e);
    }
  }

  function removeDragListeners(): void {
    window.removeEventListener('pointermove', onDragPointerMove);
    window.removeEventListener('pointerup', onDragPointerUp);
    window.removeEventListener('pointercancel', onDragPointerUp);
    if (dragFrame) {
      cancelAnimationFrame(dragFrame);
      dragFrame = 0;
    }
  }

  /** 收尾一次拖动：解绑监听、释放捕获；后端仍在拖时让它结束并保存位置。 */
  function finishDrag(): void {
    if (dragPointer < 0) return;
    const pointerId = dragPointer;
    const wasActive = dragActive;
    dragPointer = -1;
    dragActive = false;
    if (pressed === 'move') pressed = null;
    removeDragListeners();
    try {
      dragButton?.releasePointerCapture?.(pointerId);
    } catch {
      // 指针已释放 / 按钮已卸载时捕获早已失效，忽略。
    }
    dragButton = null;
    if (wasActive) void endWindowDrag().catch(() => {});
  }

  function onDragPointerDown(e: PointerEvent): void {
    if (e.button !== 0 || dragPointer >= 0) return;
    e.preventDefault();
    e.stopPropagation();
    dragPointer = e.pointerId;
    pressed = 'move';
    const button = e.currentTarget as HTMLElement;
    dragButton = button;
    try {
      button.setPointerCapture(e.pointerId);
    } catch {
      // 捕获失败不影响拖动：监听本来就在 window 上。
    }
    window.addEventListener('pointermove', onDragPointerMove);
    window.addEventListener('pointerup', onDragPointerUp);
    window.addEventListener('pointercancel', onDragPointerUp);
    beginFloatingDrag()
      .then(() => {
        // 按下后随即松开（begin 还没返回）：不要再进入拖动状态，并把后端刚建立的拖动结束掉。
        if (dragPointer !== e.pointerId) {
          void endWindowDrag().catch(() => {});
          return;
        }
        dragActive = true;
      })
      .catch((err) => {
        finishDrag();
        markFailed('move', err);
      });
  }

  function onDragPointerMove(e: PointerEvent): void {
    if (e.pointerId !== dragPointer || !dragActive || dragFrame) return;
    // 一帧只发一次 IPC：指针事件的频率远高于窗口重绘，逐条调用只会排队。
    dragFrame = requestAnimationFrame(() => {
      dragFrame = 0;
      if (!dragActive) return;
      moveWindowDrag()
        .then((alive) => {
          // 左键已在窗口外松开：后端自行结束并保存了位置，前端只收尾。
          if (!alive) finishDrag();
        })
        .catch((err) => {
          finishDrag();
          markFailed('move', err);
        });
    });
  }

  function onDragPointerUp(e: PointerEvent): void {
    if (e.pointerId !== dragPointer) return;
    finishDrag();
  }

  /** 失败项的 tooltip 显示原因，其余显示名称。 */
  function tip(action: BarAction, label: string): string {
    return failed === action && errorMessage ? errorMessage : label;
  }

  onDestroy(() => {
    clearTimeout(flashTimer);
    clearTimeout(errorTimer);
    finishDrag();
  });
</script>

<div class="bar" class:has-error={failed !== null}>
  <button
    type="button"
    class="key move"
    class:pressed={pressed === 'move'}
    class:failed={failed === 'move'}
    aria-label={$t('keyBar.move')}
    title={tip('move', $t('keyBar.move'))}
    on:pointerdown={onDragPointerDown}
    on:contextmenu|preventDefault
  >
    <Move size={20} strokeWidth={2} aria-hidden="true" />
  </button>

  <span class="sep" aria-hidden="true"></span>

  <button
    type="button"
    class="key"
    class:pressed={pressed === 'volumeDown'}
    class:failed={failed === 'volumeDown'}
    aria-label={$t('keyBar.volumeDown')}
    title={tip('volumeDown', $t('keyBar.volumeDown'))}
    on:click={() => press('volumeDown')}
    on:contextmenu|preventDefault
  >
    <Volume1 size={20} strokeWidth={2} aria-hidden="true" />
    <span class="mark" aria-hidden="true">−</span>
  </button>

  <button
    type="button"
    class="key"
    class:pressed={pressed === 'volumeUp'}
    class:failed={failed === 'volumeUp'}
    aria-label={$t('keyBar.volumeUp')}
    title={tip('volumeUp', $t('keyBar.volumeUp'))}
    on:click={() => press('volumeUp')}
    on:contextmenu|preventDefault
  >
    <Volume2 size={20} strokeWidth={2} aria-hidden="true" />
    <span class="mark" aria-hidden="true">+</span>
  </button>

  <span class="sep" aria-hidden="true"></span>

  <button
    type="button"
    class="key power"
    class:pressed={pressed === 'power'}
    class:failed={failed === 'power'}
    aria-label={$t('keyBar.power')}
    title={tip('power', $t('keyBar.power'))}
    on:click={() => press('power')}
    on:contextmenu|preventDefault
  >
    <Power size={21} strokeWidth={2} aria-hidden="true" />
  </button>
</div>

<style>
  .bar {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 2px;
    width: 100%;
    height: 100%;
    padding: 4px 6px;
    box-sizing: border-box;
    border: 1px solid var(--bar-border);
    border-radius: 11px;
    background: var(--bar-bg);
    transition: border-color 120ms ease;
  }

  .bar.has-error {
    border-color: color-mix(in srgb, var(--bar-failed) 65%, transparent);
  }

  .key {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 1px;
    width: 44px;
    height: 38px;
    padding: 0;
    border: 0;
    border-radius: 8px;
    background: transparent;
    color: var(--bar-text);
    font: inherit;
    cursor: pointer;
    touch-action: none;
    transition:
      background-color 90ms ease,
      color 90ms ease;
  }

  .key:hover {
    background: var(--bar-hover);
  }

  .key.pressed {
    background: color-mix(in srgb, var(--accent, #6366f1) 28%, transparent);
    color: var(--accent-hover, #a5b4fc);
  }

  .key.failed {
    background: color-mix(in srgb, var(--bar-failed) 22%, transparent);
    color: var(--bar-failed);
  }

  .key.move {
    cursor: grab;
  }

  .key.move.pressed {
    cursor: grabbing;
  }

  .key :global(svg) {
    display: block;
    flex: none;
  }

  .sep {
    flex: none;
    width: 1px;
    height: 20px;
    background: var(--bar-border);
  }

  .mark {
    font-size: 12px;
    font-weight: 700;
    line-height: 1;
    margin-top: 1px;
  }
</style>
