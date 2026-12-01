// 投屏悬浮按键条的入口（独立窗口，`keybar.html`）。
//
// 与主界面共用 i18n / 主题模块，但**不**引入 store：这个窗口没有主界面的配置订阅。
// 挂载后读一次配置补齐语言与主题；配置读不到时保留首帧快照与系统深浅色，
// 不影响按键本身。
import './keybar.css';
import { applyLanguage, initLanguage, isLanguagePref } from './lib/i18n';
import { applyAppearance } from './lib/theme';
import { getConfig } from './lib/api';
import KeyBar from './components/KeyBar.svelte';

initLanguage();

const app = new KeyBar({
  target: document.getElementById('keybar')!,
});

void getConfig()
  .then((cfg) => {
    if (isLanguagePref(cfg.ui?.language)) applyLanguage(cfg.ui.language);
    applyAppearance(cfg.ui);
  })
  .catch(() => {
    // 配置不可读：保留首帧语言与 CSS 的 prefers-color-scheme 兜底。
  });

export default app;
