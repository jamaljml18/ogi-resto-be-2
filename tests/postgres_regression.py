"""Disposable PostgreSQL integration checks. Never reads application .env or production credentials."""
from pathlib import Path
import os
import shutil
import socket
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
PSQL = Path(shutil.which("psql") or r"C:\Program Files\PostgreSQL\17\bin\psql.exe")
FLAGS = subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0

def main():
    with tempfile.TemporaryDirectory(prefix="ogi-pg-regression-") as tmp:
        base = Path(tmp).resolve()
        assert base.parent == Path(tempfile.gettempdir()).resolve()
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0)); port = sock.getsockname()[1]
        def run(args, sql=None):
            # pg_ctl child processes inherit pipe handles on Windows; use regular files.
            with tempfile.TemporaryFile(mode="w+", encoding="utf-8") as out, tempfile.TemporaryFile(mode="w+", encoding="utf-8") as err:
                result = subprocess.run([str(a) for a in args], input=sql, text=True,
                    stdout=out, stderr=err, creationflags=FLAGS, timeout=90)
                out.seek(0); err.seek(0)
                result.stdout = out.read(); result.stderr = err.read()
            if result.returncode:
                raise RuntimeError(result.stderr[-6000:] + result.stdout[-2000:])
            return result.stdout
        def query(sql):
            return run([PSQL,"-X","-v","ON_ERROR_STOP=1","-h","127.0.0.1","-p",port,"-U","ogi_test","-d","postgres"],sql)
        # pg_ctl starts only this newly initialized cluster on an ephemeral loopback port.
        run([PSQL.parent / "initdb.exe" if os.name == "nt" else PSQL.parent / "initdb", "-D",base/"data","-U","ogi_test","-A","trust","--no-locale","-E","UTF8"])
        ctl=PSQL.parent / ("pg_ctl.exe" if os.name == "nt" else "pg_ctl")
        started=False
        try:
            run([ctl,"-D",base/"data","-l",base/"postgres.log","-o",f"-h 127.0.0.1 -p {port}","-w","start"]); started=True
            query("CREATE ROLE anon; CREATE ROLE authenticated; CREATE ROLE service_role BYPASSRLS;")
            query((ROOT/"schema.sql").read_text(encoding="utf-8-sig"))
            for migration in sorted((ROOT/"migrations").glob("*.sql")):
                if int(migration.name[:3]) >= 9:
                    query(migration.read_text(encoding="utf-8-sig"))
            query((ROOT/"migrations"/"013_customer_security_and_attribution.sql").read_text(encoding="utf-8"))
            query((ROOT/"tests"/"postgres_regression.sql").read_text(encoding="utf-8"))
            print("PASS: migrations 009-013, profile audit, legacy mapping, settlement, attribution, permissions")
        finally:
            if started: run([ctl,"-D",base/"data","-m","fast","-w","stop"])

if __name__ == "__main__": main()
