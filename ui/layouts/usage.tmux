# Usage & Quota Explorer workspace (Explore Usage + Quota Pools + Slots & Guardrails)
new-session -n Usage
rename-window -t w1 "Usage & Quota"
set-pane -t p1 -k usage-quota -T "Usage & Quota" -S '{"chrome":"window","surface":"base"}'
select-pane -t p1
display-floating -t window-bar -k window-bar -T "Windows & Trail" -S '{"dock":"top"}'
display-floating -t toast -k toast -T "Toast" -S '{"dock":"bottom-left"}'
