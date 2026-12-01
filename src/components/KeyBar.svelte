<script lang="ts">
  // 投屏悬浮按键条（独立窗口，见 `keybar.html`）。
  //
  // 只做三件事：按下去立即给视觉反馈、把按键排进队列逐个发送（避免连点时堆一串
  // adb 进程）、失败时把出错的按钮标红并在 tooltip 里给出原因。
  import { onDestroy } from 'svelte';
  import { Power, Volume1, Volume2 } from 'lucide-svelte';
  import { pressFloatingKey, type FloatingKey } from '../lib/api';
  import { t } from '../lib/i18n';
  import { errorText } from '../lib/message';

  /** 按压反馈的保留时长：只负责“这一下按到了”，不等待 adb 返回。 */
  const FLASH_MS = 150;
  /** 失败提示保留时长；这期间按钮的 tooltip 换成具体原因。 */
  const ERROR_MS = 4000;

  let pressed: FloatingKey | null = null;
  let failed: FloatingKey | null = null;
  let errorMessage = '';
  let flashTimer: ReturnType<typeof setTimeout> | undefined;
  let errorTimer: ReturnType<typeof setTimeout> | undefined;

  // 串行发送：一次按键对应一次 adb 调用，连点时排队而不是并发拉起多个 adb。
  let chain: Promise<void> = Promise.resolve();

  function flash(key: FloatingKey): void {
    pressed = key;
    clearTimeout(flashTimer);
    flashTimer = setTimeout(() => {
      if (pressed === key) pressed = null;
    }, FLASH_MS);
  }

  function press(key: FloatingKey): void {
    flash(key);
    // 末尾的 catch 兜住 send 自身意外抛出的情况，保证队列不会被一次失败卡死。
    chain = chain.then(() => send(key)).catch(() => {});
  }

  async function send(key: FloatingKey): Promise<void> {
    try {
      await pressFloatingKey(key);
    } catch (e) {
      failed = key;
      errorMessage = errorText(e);
      clearTimeout(errorTimer);
      errorTimer = setTimeout(() => {
        if (failed === key) {
          failed = null;
          errorMessage = '';
        }
      }, ERROR_MS);
    }
  }

  /** 失败按钮的 tooltip 显示原因，其余显示按键名称。 */
  function tip(key: FloatingKey, label: string): string {
    return failed === key && errorMessage ? errorMessage : label;
  }

  onDestroy(() => {
    clearTimeout(flashTimer);
    clearTimeout(errorTimer);
  });
</script>

<div class="bar" class:has-error={failed !== null}>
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
    <Volume1 size={17} strokeWidth={2} aria-hidden="true" />
    <span class="mark" aria-hidden="true">−</span>
  </button>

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
    <Power size={18} strokeWidth={2} aria-hidden="true" />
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
    <Volume2 size={17} strokeWidth={2} aria-hidden="true" />
    <span class="mark" aria-hidden="true">+</span>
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
    padding: 4px 5px;
    box-sizing: border-box;
    border: 1px solid var(--bar-border);
    border-radius: 10px;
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
    width: 38px;
    height: 32px;
    padding: 0;
    border: 0;
    border-radius: 7px;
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

  .key :global(svg) {
    display: block;
    flex: none;
  }

  .mark {
    font-size: 11px;
    font-weight: 700;
    line-height: 1;
    margin-top: 1px;
  }
</style>
