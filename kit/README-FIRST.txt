tpgd live kit - Fedora GNOME (Wayland) on x86_64, Dell XPS 15 9530 touchpad

Nothing gets installed. Read GUIDE.md first. In a terminal, inside this folder:

  bash smoke-test.sh                 optional: self-test, no sudo, opens no device
  bash start.sh preflight            read-only checks (needs sudo)
  bash start.sh preview              dry run: touchpad NOT grabbed, logs what it would do
  bash start.sh trial --minutes 3    live trial (default 10 min, max 60)

Stop at any time, any one of:
  Ctrl+C in that terminal  |  bash stop.sh  (another terminal)  |  hold 5 fingers ~1 s

If tpgd stops for any reason the kernel hands the touchpad straight back to GNOME.
If the touchpad ever seems dead after stopping:   bash stop.sh --force

Logs: ~/tpgd-logs/  (RAM on a live USB - copy them off before rebooting)
Files: bin/tpgd (x86_64), start.sh, stop.sh, smoke-test.sh, GUIDE.md, fixtures/ (synthetic
test data only, no personal recordings), BUILD-INFO.txt, SHA256SUMS, LICENSE.
