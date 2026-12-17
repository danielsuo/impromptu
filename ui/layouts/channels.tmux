# 3-column Channel View workspace (Channels #tag, Root Posts, optional Thread)
new-session -n Channels
rename-window -t w1 Channels
set-pane -t p1 -k channels -T "Channels" -S '{"chrome":"none","surface":"canvas"}'
split-window -t p1 -h -r 0.20 -k channel-feed -T "Channel" -S '{"chrome":"none","surface":"base"}'
split-window -t p2 -h -r 0.60 -k thread -T "Thread" -S '{"chrome":"none","surface":"high"}'
select-pane -t p2
display-floating -t window-bar -k window-bar -T "Windows & Trail" -S '{"dock":"top"}'
display-floating -t toast -k toast -T "Toast" -S '{"dock":"bottom-left"}'
