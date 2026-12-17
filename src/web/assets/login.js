// The sign-in form (#34: moved out of login.html, no inline script under the CSP).
const form = document.getElementById('login-form');
const errorBox = document.getElementById('login-error');
const button = document.getElementById('login-btn');

function showError(message) {
    errorBox.textContent = message;
    errorBox.hidden = false;
}

form.addEventListener('submit', async (event) => {
    event.preventDefault();
    errorBox.hidden = true;
    button.disabled = true;
    try {
        const response = await fetch('/auth/login', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                username: document.getElementById('username').value,
                password: document.getElementById('password').value,
            }),
        });
        if (response.status === 204) {
            let me = null;
            try { me = await fetch('/api/me'); } catch (e) {}
            if (me && me.status === 401) {
                showError('Your browser did not keep the sign-in. Open Interlude at its https address.');
                return;
            }
            location.href = '/';
            return;
        }
        if (response.status === 401) {
            let message = 'Wrong username or password';
            try { message = (await response.json()).error || message; } catch (e) {}
            showError(message);
        } else if (response.status === 502) {
            showError('Navidrome is not reachable. Try again in a moment.');
        } else {
            showError('Sign-in failed (HTTP ' + response.status + ').');
        }
    } catch (err) {
        showError('Could not reach Interlude. Check your connection.');
    } finally {
        button.disabled = false;
    }
});
