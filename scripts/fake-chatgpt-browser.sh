#!/bin/sh
# Stands in for the browser (AR_TEST_BROWSER) of a ChatGPT sign-in: it doesn't open the page, which is OpenAI's, but
# comes straight back to the app with a code, as a signed-in browser would. The address it comes back on is written to
# $HOME/openai/address; with $HOME/openai/browser-stays there, it stops at that, as a browser that didn't open.
state=$(printf %s "$1" | sed -n 's/.*[?&]state=\([^&]*\).*/\1/p')
address="http://$AGENT_HUB_CHATGPT_CALLBACK:1455/auth/callback?code=code&state=$state"
printf %s "$address" >"$HOME/openai/address"
[ -e "$HOME/openai/browser-stays" ] || curl --silent --noproxy '*' --output /dev/null "$address"
