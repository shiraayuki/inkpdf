inkpdf for Windows (x86-64)
===========================

Start bin\inkpdf.exe. Nothing needs installing: the folder holds the app
and everything it needs, and can live anywhere.

Drawing
-------

inkpdf draws its window with OpenGL (through Direct Composition), and
falls back to drawing in software where OpenGL can't start. Should the
window show black borders or other drawing faults, start it with the
environment variable GSK_RENDERER=cairo to draw in software throughout;
the first line of inkpdf-perf.log says which renderer was used.

Timings
-------

Start inkpdf-perf.bat instead, and inkpdf writes timings to
inkpdf-perf.log next to it: how long loading a PDF took, how long each
page took to render, and, while scrolling or zooming, the frames per
second and how long drawing them took. Opening the same PDF on another
system the same way gives numbers to compare.

Checking the sandbox
--------------------

PDFs are read and rendered by separate worker processes that can't write
files or start programs. To see that this holds on this computer, start
inkpdf-selftest.bat. It should show "write: blocked", "exec: blocked" and
"read: allowed" (also kept in selftest.txt).
