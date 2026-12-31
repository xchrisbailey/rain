(() => {
  // Click-to-copy buttons for quickstart, CLI, and MCP snippets
  document.querySelectorAll('[data-copy]').forEach((btn) => {
    btn.addEventListener('click', () => {
      const text = btn.getAttribute('data-copy') || '';
      const label = btn.getAttribute('data-label') || 'Copy';
      const done = () => {
        btn.textContent = 'Copied!';
        btn.classList.add('is-copied');
        window.setTimeout(() => {
          btn.textContent = label;
          btn.classList.remove('is-copied');
        }, 1400);
      };
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).then(done).catch(done);
      } else {
        done();
      }
    });
  });

  // Hero quickstart switcher (MCP / Skill / Build)
  const quickRoot = document.querySelector('[data-quick-root]');
  if (quickRoot) {
    const cmdEl = quickRoot.querySelector('[data-quick-cmd]');
    const copyBtn = quickRoot.querySelector('[data-quick-copy]');
    const tabs = quickRoot.querySelectorAll('[data-quick-btn]');
    tabs.forEach((tab) => {
      tab.addEventListener('click', () => {
        const cmd = tab.getAttribute('data-cmd') || '';
        tabs.forEach((t) => {
          const active = t === tab;
          t.classList.toggle('is-active', active);
          t.setAttribute('aria-pressed', active ? 'true' : 'false');
        });
        if (cmdEl) cmdEl.textContent = cmd;
        if (copyBtn) copyBtn.setAttribute('data-copy', cmd);
      });
    });
  }

  // Interactive Open-Notebook 3-tab explorer
  const notebookRoot = document.querySelector('[data-notebook-root]');
  if (notebookRoot) {
    const tabs = Array.from(notebookRoot.querySelectorAll('[data-notebook-btn]'));
    const panels = Array.from(notebookRoot.querySelectorAll('[data-notebook-panel]'));
    const selectTab = (key) => {
      tabs.forEach((t) => {
        const active = t.getAttribute('data-notebook-btn') === key;
        t.classList.toggle('is-active', active);
        t.setAttribute('aria-selected', active ? 'true' : 'false');
        t.setAttribute('tabindex', active ? '0' : '-1');
      });
      panels.forEach((p) => {
        p.hidden = p.getAttribute('data-notebook-panel') !== key;
      });
    };
    tabs.forEach((tab, idx) => {
      tab.addEventListener('click', () => {
        selectTab(tab.getAttribute('data-notebook-btn') || 'page');
      });
      tab.addEventListener('keydown', (e) => {
        if (e.key !== 'ArrowRight' && e.key !== 'ArrowLeft') return;
        e.preventDefault();
        const dir = e.key === 'ArrowRight' ? 1 : -1;
        const next = tabs[(idx + dir + tabs.length) % tabs.length];
        next.focus();
        selectTab(next.getAttribute('data-notebook-btn') || 'page');
      });
    });
  }

  // Interactive Theme Preset & Light/Dark preview
  const themeStage = document.querySelector('[data-theme-stage]');
  if (themeStage) {
    const presetBtns = document.querySelectorAll('[data-theme-preset]');
    const modeBtns = document.querySelectorAll('[data-theme-mode]');
    const statusEl = themeStage.querySelector('[data-theme-status]');
    const labels = {
      atelier: 'Atelier (Studio)',
      sunshower: 'Sunshower Glass',
      cloudberry: 'Cloudberry Plush',
      greenhouse: 'Prism Greenhouse',
    };
    const syncStatus = () => {
      if (!statusEl) return;
      const preset = themeStage.getAttribute('data-preset') || 'sunshower';
      const mode = themeStage.getAttribute('data-mode') || 'light';
      statusEl.textContent = `${labels[preset] || preset} · ${mode}`;
    };
    presetBtns.forEach((btn) => {
      btn.addEventListener('click', () => {
        const preset = btn.getAttribute('data-theme-preset') || 'atelier';
        themeStage.setAttribute('data-preset', preset);
        presetBtns.forEach((b) => {
          const active = b === btn;
          b.classList.toggle('is-active', active);
          b.setAttribute('aria-pressed', active ? 'true' : 'false');
        });
        syncStatus();
      });
    });
    modeBtns.forEach((btn) => {
      btn.addEventListener('click', () => {
        const mode = btn.getAttribute('data-theme-mode') || 'light';
        themeStage.setAttribute('data-mode', mode);
        modeBtns.forEach((b) => {
          const active = b === btn;
          b.classList.toggle('is-active', active);
          b.setAttribute('aria-pressed', active ? 'true' : 'false');
        });
        syncStatus();
      });
    });
    syncStatus();
  }

  // Mobile handbook sidebar toggle
  const navToggle = document.querySelector('[data-nav-toggle]');
  const sidebar = document.querySelector('[data-docs-sidebar]');
  if (navToggle && sidebar) {
    navToggle.addEventListener('click', () => {
      const open = sidebar.classList.toggle('is-open');
      navToggle.setAttribute('aria-expanded', open ? 'true' : 'false');
    });
    sidebar.querySelectorAll('a').forEach((link) => {
      link.addEventListener('click', () => {
        sidebar.classList.remove('is-open');
        navToggle.setAttribute('aria-expanded', 'false');
      });
    });
  }
})();
