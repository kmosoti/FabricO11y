'use strict';
const note = document.createElement('p');
note.setAttribute('role','status');
function shellStatus() {
  if (!navigator.serviceWorker?.controller) note.textContent = 'Shell inactive. Return to setup and enable it before opening the application.';
  else if (!navigator.onLine) note.textContent = 'Offline: application shell only. A current query and authorization require a connection.';
  else note.textContent = 'Public shell active. Connection and authorization are checked when a query is made.';
}
document.addEventListener('DOMContentLoaded', () => { document.body.prepend(note); shellStatus(); });
window.addEventListener('online', shellStatus);
window.addEventListener('offline', shellStatus);
