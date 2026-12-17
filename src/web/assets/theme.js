// Set the saved theme before the first paint (#34: no inline script under the CSP).
try { document.documentElement.setAttribute('data-theme', localStorage.getItem('theme') || 'dark'); } catch (e) {}
