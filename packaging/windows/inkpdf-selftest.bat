@echo off
rem Checks that the PDF workers' sandbox holds here (see README.txt).
"%~dp0bin\inkpdf.exe" --pdf-sandbox-selftest > "%~dp0selftest.txt"
type "%~dp0selftest.txt"
pause
