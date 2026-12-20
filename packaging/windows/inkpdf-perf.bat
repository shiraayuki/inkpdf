@echo off
rem Starts inkpdf with its timings written to inkpdf-perf.log next to
rem this file (see README.txt).
set INKPDF_PERF=%~dp0inkpdf-perf.log
start "" "%~dp0bin\inkpdf.exe" %*
