// Show the steps for the browser in use (Chrome on iPhone installs the profile through Files).
var ua = navigator.userAgent;
  if (/CriOS/.test(ua)) {
    document.getElementById('chrome').hidden = false;
    document.getElementById('safari').hidden = true;
    document.getElementById('browser').textContent = 'Chrome';
  } else if (/FxiOS|EdgiOS/.test(ua)) {
    document.getElementById('browser').textContent = /FxiOS/.test(ua) ? 'Firefox' : 'Edge';
    document.getElementById('chrome').hidden = false;
    document.getElementById('safari').hidden = true;
  }
