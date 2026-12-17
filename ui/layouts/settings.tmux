# Single-pane Settings layout showing combined editable configuration
new-session -n Settings
rename-window -t w1 Settings
set-pane -t p1 -k settings -T "Settings" -S '{"chrome":"window","surface":"base"}'
display-floating -t window-bar -k window-bar -T "Windows & Trail" -S '{"dock":"top"}'
display-floating -t toast -k toast -T "Toast" -S '{"dock":"bottom-left"}'
