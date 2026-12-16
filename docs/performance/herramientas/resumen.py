"""Resume uno o varios CSV del diagnóstico de rendimiento de MultiCast Studio.

    python resumen.py medicion.csv                      # tabla de todas las etapas
    python resumen.py medicion.csv --desde 30 --hasta 90
    python resumen.py a1.csv a2.csv b1.csv b2.csv       # comparación de las métricas clave

--desde/--hasta son segundos desde que empezó la medición (columna t_s): úsalos para quedarte
con el tramo estable (sin arranque, sin cambios de escena).
Solo usa la biblioteca estándar de Python.
"""
import argparse
import collections
import csv
import statistics

CLAVE = [
    "cpu.app_total", "cpu.proceso_hijo.ffmpeg.exe", "cpu.hilo.interfaz", "cpu.hilo.compositor",
    "cpu.hilo.captura-dxgi", "cpu.hilo.(sin nombre)", "cpu.hilo.ffmpeg-entrada-video", "cpu.hilo.diagnostico",
    "interfaz.fotograma", "captura.copia_a_ram", "compositor.preparacion", "compositor.subida_texturas",
    "compositor.copia_nv12", "compositor.espera_gpu_lectura", "compositor.gpu_escena", "compositor.gpu_nv12",
    "compositor.fotograma_total", "ffmpeg.escritura_video", "rtmp.envio",
]


def cargar(path, desde, hasta):
    filas = [r for r in csv.DictReader(open(path, encoding="utf8")) if desde <= float(r["t_s"]) <= hasta]
    seg = len({r["t_s"] for r in filas}) or 1
    acc = collections.defaultdict(lambda: {"tipo": "", "n": 0, "suma": 0.0, "p95": [], "max": 0.0, "bytes": 0, "desc": 0, "cola": 0, "cpu": [], "ram": []})
    for r in filas:
        a = acc[r["etapa"]]
        a["tipo"] = r["tipo"]
        n = int(r["muestras"] or 0)
        a["n"] += n
        if r["prom_ms"]:
            a["suma"] += float(r["prom_ms"]) * n
            a["p95"].append(float(r["p95_ms"]))
            a["max"] = max(a["max"], float(r["max_ms"]))
        a["bytes"] += int(r["bytes"] or 0)
        a["desc"] += int(r["descartados"] or 0)
        a["cola"] = max(a["cola"], int(r["cola_max"] or 0))
        if r["cpu_pct"]:
            a["cpu"].append(float(r["cpu_pct"]))
        if r["ram_mb"]:
            a["ram"].append(float(r["ram_mb"]))
    return seg, acc


def celda(a, seg):
    if a["cpu"]:
        return f"{statistics.mean(a['cpu']):6.2f} % CPU"
    if a["p95"]:
        return f"{a['n'] / seg:5.1f}/s {a['suma'] / max(1, a['n']):6.2f} ms (p95 {statistics.median(a['p95']):.2f})"
    return f"{a['n'] / seg:5.1f}/s desc {a['desc']} cola {a['cola']}"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("csv", nargs="+")
    ap.add_argument("--desde", type=float, default=0)
    ap.add_argument("--hasta", type=float, default=1e9)
    a = ap.parse_args()
    if len(a.csv) == 1:
        seg, acc = cargar(a.csv[0], a.desde, a.hasta)
        print(f"{seg} s medidos")
        print(f"{'etapa':42} {'tipo':8} {'/s':>7} {'prom ms':>8} {'p95 ms':>7} {'máx ms':>8} {'MB/s':>7} {'desc':>5} {'cola':>5} {'CPU %':>6} {'RAM MB':>7}")
        for k, v in sorted(acc.items(), key=lambda kv: (kv[1]["tipo"] == "uso", -(statistics.mean(kv[1]["cpu"]) if kv[1]["cpu"] else 0), kv[0])):
            prom = f"{v['suma'] / max(1, v['n']):8.3f}" if v["p95"] else " " * 8
            p95 = f"{statistics.median(v['p95']):7.3f}" if v["p95"] else " " * 7
            mx = f"{v['max']:8.2f}" if v["p95"] else " " * 8
            cpu = f"{statistics.mean(v['cpu']):6.2f}" if v["cpu"] else " " * 6
            ram = f"{max(v['ram']):7.0f}" if v["ram"] else " " * 7
            print(f"{k[:42]:42} {v['tipo']:8} {v['n'] / seg:7.1f} {prom} {p95} {mx} {v['bytes'] / seg / 1e6:7.1f} {v['desc']:5} {v['cola']:5} {cpu} {ram}")
        return
    datos = [cargar(p, a.desde, a.hasta) for p in a.csv]
    print(f"{'métrica':34}" + "".join(f"{p[-28:]:>34}" for p in a.csv))
    for k in CLAVE:
        print(f"{k:34}" + "".join(f"{(celda(acc[k], seg) if k in acc else '-'):>34}" for seg, acc in datos))


if __name__ == "__main__":
    main()
