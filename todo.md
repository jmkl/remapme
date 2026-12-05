please refactor out the overlay.rs. and remove overlay_reactor
currently the overlay content are map macropad 12 key with 3 knob
which is  bind to F13-F24 and V_NUMPAD1 - VK_NUMPAD9 for knob (1ccw 2press 3 cw and soon);
what i want is another layout like whichkey
+---------------------------+
| MOD1        activeapp.exe |
| a     : key desciption    |
| b     : key description   |
| c     : key description   |
+---------------------------+
for the layout alignment make it dynamic to its parent, in config
align = bottom-left | bottom-right
for macropad layout. it will only show F13-F24 VNUMPAD1-9

an for the list key, it will show all the key that currently available
in the config base on which layer are active