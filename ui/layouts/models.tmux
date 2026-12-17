# Models Observatory workspace (focused single-pane Models & Quota; Agent Switch opens via popup/split)
new-session -n Models
rename-window -t w1 Models
set-pane -t p1 -k models -T "Models & Quota" -S '{"chrome":"window","surface":"base"}'
select-pane -t p1
display-floating -t window-bar -k window-bar -T "Windows & Trail" -S '{"dock":"top"}'
display-floating -t toast -k toast -T "Toast" -S '{"dock":"bottom-left"}'
