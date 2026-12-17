# Live @imp/components Component Gallery workspace (light/dark, focus, hover, empty, loading, motion)
new-session -n Components
rename-window -t w1 "Component Gallery"
set-pane -t p1 -k component-gallery -T "Component Gallery" -S '{"chrome":"window","surface":"base"}'
select-pane -t p1
display-floating -t window-bar -k window-bar -T "Windows & Trail" -S '{"dock":"top"}'
display-floating -t toast -k toast -T "Toast" -S '{"dock":"bottom-left"}'
