// Show the steps for the phone and browser in use, then find a working HTTPS address for the app.
(function () {
  var ua = navigator.userAgent, $ = function (id) { return document.getElementById(id); };
  var android = /Android/.test(ua), samsung = /SamsungBrowser/.test(ua);
  var iosOther = /CriOS|FxiOS|EdgiOS/.test(ua);
  if (android) {
    $('android').hidden = false;
    $('browser').textContent = samsung ? 'Android · Samsung Internet' : 'Android · Chrome';
    $('installHow').innerHTML = samsung
      ? 'tap <b>☰</b> (bottom right) › <b>Add page to</b> › <b>Home screen</b>, or the install icon in the address bar'
      : 'tap <b>Install app</b> in the app, or <b>⋮</b> › <b>Add to home screen</b> › <b>Install</b>';
  } else if (iosOther) {
    $('iosChrome').hidden = false; $('iosPrint').hidden = false;
    $('browser').textContent = /CriOS/.test(ua) ? 'iPhone · Chrome' : /FxiOS/.test(ua) ? 'iPhone · Firefox' : 'iPhone · Edge';
    $('installHow').innerHTML = 'tap <b>Share</b> (right of the address bar) › <b>Add to Home Screen</b>';
  } else {
    $('safari').hidden = false; $('iosPrint').hidden = false;
    $('browser').textContent = /iPhone|iPad/.test(ua) ? 'iPhone · Safari' : 'Browser';
    $('installHow').innerHTML = 'tap <b>Share</b> › <b>Add to Home Screen</b>';
  }
  // Android saves the certificate as a plain file; Settings installs it from Downloads.
  if (android) $('certLink').href = '/ca-android.crt';

  // Try the PC's name first, then its IP address. A no-cors request succeeds only if the
  // phone trusts the certificate and can reach the PC, which is exactly what the app needs.
  var urls = ['{{APP_URL}}', '{{IP_URL}}'];
  function probe(u) {
    var c = new AbortController(), t = setTimeout(function () { c.abort(); }, 4000);
    return fetch(u + 'manifest.webmanifest', { mode: 'no-cors', cache: 'no-store', signal: c.signal })
      .then(function () { return u; }).finally(function () { clearTimeout(t); });
  }
  function check() {
    var r = $('result'); r.hidden = false; r.className = 'tip'; r.textContent = 'Checking…';
    probe(urls[0]).catch(function () { return probe(urls[1]); }).then(function (u) {
      r.className = 'tip ok';
      r.innerHTML = '✓ Your phone trusts your PC. The app is at <code>' + u + '</code>.';
      $('open').href = u; $('open').classList.remove('off');
    }, function () {
      r.className = 'tip bad';
      r.innerHTML = 'Not yet. Make sure the certificate is installed (step 1), the phone is on the same Wi-Fi as the PC, and the PC app is running. Then try again.';
    });
  }
  $('check').onclick = check;
  check();
})();
