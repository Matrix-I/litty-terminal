# Desktop notifications

Native macOS notification integration is included in v0.13.0; remaining desktop
acceptance moves to [v0.14.0](../plans/0.14.0.md#macos-app-activation-acceptance). See the
[validation report](../validation/macos-app-activation-2026-11-15.md) for tested
coverage and open checks. Cross-process foreground activation remains limited.

Programs running inside Litty can request a notification using OSC 9 or OSC 777:

```sh
printf '\033]9;Task finished\007'
printf '\033]777;notify;Build finished;The build completed successfully\007'
```

## Claude Code

Claude Code's default notification channel (`auto`) recognizes only a few
terminals and sends nothing in Litty, so permission prompts and "waiting for
your input" go unnoticed. Choose a channel that Litty understands, either in
`/config` or by setting this key in `~/.claude.json`:

```json
"preferredNotifChannel": "ghostty"
```

`ghostty` sends OSC 777 with the title "Claude Code"; `iterm2` sends OSC 9,
shown under the title "Litty". Litty shows at most one notification per
second, so prompts that arrive together may produce a single notification.
Checked with Claude Code 2.1.335 on Linux (2026-12-03): with
`TERM_PROGRAM=litty`, the `ghostty` channel emitted
`ESC ] 777;notify;Claude Code;Claude is waiting for your input`.

## Sound

On macOS, notifications play a sound: the default notification sound from the
packaged app, and Glass through the standalone helper. To turn it off, open
System Settings ▸ Notifications and switch off "Play sound for notification"
for Litty, or for the helper (Script Editor). Litty's own notices, such as
"Litty Update Available", always use the helper, also in the packaged app, so
the Script Editor setting controls their sound. If you allowed notifications in
an earlier version and they stay silent, check that this setting is on for
Litty.

On Linux, the notification server decides whether a notification makes a
sound.

## macOS app builds

Run the packaged `Litty.app` for native notifications under Litty's identity.
The first notification requests permission; allow it to enable delivery. If
permission is denied or unavailable (for example, a relocated or re-signed
bundle), Litty shows the notification through the standalone helper instead:
it still appears, but without Litty's identity or click routing. After
choosing Don't Allow, notifications therefore keep appearing under the
helper's identity; turn them off in System Settings ▸ Notifications for that
helper (Script Editor) if you do not want them. Delivery, single-process
click focus and cold-launch clicks have been verified under the real
`com.litty.terminal` identity. The app bundle supplies the notification
icon through its `Litty.icns` resource.
Setting the terminal window title or Dock icon does not replace that resource.

Click routing targets the originating live pane, including its current tab
and window after a tab move. While Litty is running, a closed pane is ignored
without creating a replacement window. If Litty has fully exited and an old
notification relaunches it, Litty opens one fresh window using its normal
startup directory. It does not restore the exited pane or its shell session.
Clean quits withdraw that process's notifications, both through Cmd+Q and
through quit requests from macOS such as Dock Quit. An old notification may
remain after a crash.

With several Litty processes running, macOS may hand a click to a process
other than its origin. Litty forwards it, so the right pane is selected, but
on macOS 14 and later the origin's window may stay behind other apps. Keep
one installed copy of Litty.app: duplicate copies registered with the same
bundle identifier can make macOS launch or activate the wrong copy. See the
validation report for the maintainer's completed UI checks and the remaining
runtime/review limits.

Ordinary launches remain independent. Notification clicks route to their exact
origin rather than the newest process selected by `+reuse`.

## Standalone macOS binaries

A macOS binary run outside an app bundle retains the existing helper delivery
path. Its notification identity/icon and click behavior do not represent the
packaged app's native integration.

## Linux

Notifications go to the desktop's notification server
(`org.freedesktop.Notifications`) over the session D-Bus. Clicking one restores
its window and selects the pane that sent it, in the process that sent it. On
Wayland the server's activation token is used to request focus; the compositor
may still refuse it. GNOME also removes a Litty notification from its list
once any Litty window gains focus.

Litty falls back to `notify-send`, without click routing, when there is no
session bus or notification server, or when the server refuses the
notification.

A clean quit withdraws the notifications that process still shows, as on
macOS: Litty asks the server to close them (`CloseNotification`) and waits at
most 100 ms for the ids of notifications that were only just sent. The
`notify-send` fallback cannot be withdrawn, and a notification that was
dismissed, forgotten past the 32 Litty tracks, or still unanswered after the
wait stays. Exits caused by SIGTERM, SIGHUP or SIGINT, and crashes, do not
withdraw. Focusing a window does not withdraw on either platform; the GNOME
behavior above is the shell's own.

Checked on GNOME (Wayland session, 2026-11-17) with both the default X11
backend and `LITTY_BACKEND=wayland`: with three windows open, a click raised
the window that sent the notification, dismissing a notification changed
nothing, and with an unreachable bus the `notify-send` fallback ran. Pane
selection inside a split is covered by unit tests only; KDE and sway were not
tested.
