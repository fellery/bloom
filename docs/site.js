/* Theme toggle and motion preferences, shared by every page.

   The theme is set before first paint by the inline script in each page's
   head, so this file only wires the button. A saved choice wins; with none,
   the page follows the system setting, including when it changes while open.

   The demo video has no autoplay attribute. It starts here unless the reader
   asked for reduced motion, in which case it shows its poster and controls. */

(function () {
  var root = document.documentElement;
  var BAR = { dark: '#08090b', light: '#f4f4f2' };
  var still = matchMedia('(prefers-reduced-motion: reduce)');
  var button = document.querySelector('.theme-toggle');
  var fading = 0;

  function current() {
    return root.dataset.theme === 'light' ? 'light' : 'dark';
  }

  function label() {
    if (!button) return;
    var dark = current() === 'dark';
    button.setAttribute('aria-label', dark ? 'Switch to the light theme' : 'Switch to the dark theme');
    button.title = dark ? 'Light theme' : 'Dark theme';
  }

  function apply(next) {
    root.dataset.theme = next;
    var bar = document.querySelector('meta[name="theme-color"]');
    if (bar) bar.content = BAR[next];
    label();
  }

  if (button) {
    button.hidden = false;
    label();
    button.addEventListener('click', function () {
      var next = current() === 'dark' ? 'light' : 'dark';
      if (!still.matches) {
        root.classList.add('theming');
        clearTimeout(fading);
        fading = setTimeout(function () {
          root.classList.remove('theming');
        }, 500);
      }
      apply(next);
      try {
        localStorage.setItem('theme', next);
      } catch (e) {}
    });
  }

  matchMedia('(prefers-color-scheme: light)').addEventListener('change', function (e) {
    var chosen = null;
    try {
      chosen = localStorage.getItem('theme');
    } catch (err) {}
    if (!chosen) apply(e.matches ? 'light' : 'dark');
  });

  document.querySelectorAll('video[data-autoplay]').forEach(function (video) {
    function sync() {
      if (still.matches) {
        video.pause();
        video.controls = true;
      } else {
        video.controls = false;
        var playing = video.play();
        if (playing && playing.catch) playing.catch(function () {});
      }
    }
    sync();
    still.addEventListener('change', sync);
  });
})();
