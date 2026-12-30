"""Makes monaco.zip from the monaco-editor package on npm (MIT, licence and notices inside):

    python pack.py path/to/package monaco.zip      # the package's own folder, with min/ in it

Left out: the TypeScript, CSS and HTML checkers (9 MB) and the translations. Now in it: 0.58.0.
"""
import pathlib, re, sys, zipfile

package, out = pathlib.Path(sys.argv[1]), sys.argv[2]
skip = re.compile(r"nls/lang/|assets/(ts|css|html)\.worker")
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    files = [(f, f.relative_to(package / "min").as_posix()) for f in sorted((package / "min").rglob("*")) if f.is_file()]
    for f, name in files + [(package / "LICENSE", "LICENSE.txt"), (package / "ThirdPartyNotices.txt", "ThirdPartyNotices.txt")]:
        if not skip.search(name):
            # a fixed date: the same package gives the same zip
            info = zipfile.ZipInfo(name, (2026, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            z.writestr(info, f.read_bytes())
