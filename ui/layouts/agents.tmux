# Agents Observatory workspace (Swarm Agents + unified Agent Detail with Trajectory & Steer)
new-session -n Agents
rename-window -t w1 Agents
set-pane -t p1 -k agent-manager -T "Swarm Agents" -S '{"chrome":"window","surface":"canvas"}'
split-window -t p1 -h -r 0.44 -k agent-detail -T "Agent Detail" -S '{"chrome":"window","surface":"base"}'
select-pane -t p1
display-floating -t window-bar -k window-bar -T "Windows & Trail" -S '{"dock":"top"}'
display-floating -t toast -k toast -T "Toast" -S '{"dock":"bottom-left"}'
