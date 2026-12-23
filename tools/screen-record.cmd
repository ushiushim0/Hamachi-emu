@echo off
rem Double-click: records the phone's screen into Videos\Hamachi until Enter is pressed (tools\screen-record.py).
python "%~dp0screen-record.py" %*
pause
