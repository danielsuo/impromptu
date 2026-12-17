# Default Impromptu 7-Window workspace ("Projects" + "Impromptu" + "Project Work" + "Agents" + "Models" + "Channels" + "Usage")
new-session -n impromptu
new-window -t s1 -n Projects
kill-window -t w1
set-pane -t p2 -k projects -T "Projects"
split-window -t p2 -h -r 0.36 -k project-detail -T "Project Details"
select-pane -t p2
new-window -t s1 -n Impromptu -k nodes -T "Requests & Tasks" -S '{"scope":"work"}'
split-window -t p4 -h -r 0.34 -k node-detail -T "Ideas & Detail"
split-window -t p5 -h -r 0.50 -k health -T "Code Health"
split-window -t p5 -v -r 0.48 -k conversation -T "Discussion"
split-window -t p6 -v -r 0.48 -k roadmap -T "Features & Roadmap"
select-pane -t p4
new-window -t s1 -n "Project Work" -k nodes -T "Outstanding Tasks" -S '{"scope":"outstanding"}'
split-window -t p9 -h -r 0.32 -k node-detail -T "Task / Detail"
split-window -t p10 -h -r 0.50 -k conversation -T "Conversations"
select-pane -t p9
new-window -t s1 -n Agents -k agent-manager -T "Agent Manager" -S '{"chrome":"window","surface":"canvas"}'
split-window -t p12 -h -r 0.44 -k agent-detail -T "Agent Detail" -S '{"chrome":"window","surface":"base"}'
select-pane -t p12
new-window -t s1 -n Models -k models -T "Models & Quota" -S '{"chrome":"window","surface":"base"}'
select-pane -t p14
new-window -t s1 -n Channels -k channels -T "Channels" -S '{"chrome":"none","surface":"canvas"}'
split-window -t p15 -h -r 0.20 -k channel-feed -T "Channel" -S '{"chrome":"none","surface":"base"}'
split-window -t p16 -h -r 0.60 -k thread -T "Thread" -S '{"chrome":"none","surface":"high"}'
select-pane -t p16
new-window -t s1 -n Usage -k usage-quota -T "Usage & Quota" -S '{"chrome":"window","surface":"base"}'
select-pane -t p18
select-window -t w7
display-floating -t window-bar -k window-bar -T "Windows & Trail" -S '{"dock":"top"}'
display-floating -t toast -k toast -T "Toast" -S '{"dock":"bottom-left"}'
