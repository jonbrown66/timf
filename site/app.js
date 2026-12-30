(() => {
  const toggle = document.getElementById("lang-toggle");
  const copyBtn = document.getElementById("copy-cmd");
  const hashCmd = document.getElementById("hash-cmd");

  let lang = "zh";

  function applyLang(next) {
    lang = next;
    document.documentElement.lang = lang === "zh" ? "zh-CN" : "en";
    document.querySelectorAll("[data-zh][data-en]").forEach((el) => {
      el.textContent = lang === "zh" ? el.dataset.zh : el.dataset.en;
    });
    if (toggle) {
      toggle.textContent = lang === "zh" ? "EN" : "中文";
    }
  }

  toggle?.addEventListener("click", () => {
    applyLang(lang === "zh" ? "en" : "zh");
  });

  copyBtn?.addEventListener("click", async () => {
    if (!hashCmd) return;
    try {
      await navigator.clipboard.writeText(hashCmd.textContent || "");
      const prev = copyBtn.textContent;
      copyBtn.textContent = lang === "zh" ? "已复制" : "Copied";
      setTimeout(() => {
        copyBtn.textContent = prev || (lang === "zh" ? "复制" : "Copy");
      }, 1400);
    } catch {
      copyBtn.textContent = lang === "zh" ? "复制失败" : "Failed";
    }
  });
})();
