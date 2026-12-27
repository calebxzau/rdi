@echo off
python -B "%~dp0darwin_link.py" %*
exit /b %errorlevel%
