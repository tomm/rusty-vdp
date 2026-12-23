all: vdpbench.bin termbench.bin

BENCH_INCS := bench_harness.inc bench_rand.inc bench_report.inc vdpbench_tables.inc

vdpbench.bin: vdpbench.asm $(BENCH_INCS)
	ez80asm vdpbench.asm vdpbench.bin

termbench.bin: termbench.asm $(BENCH_INCS)
	ez80asm termbench.asm termbench.bin

vdpbench_tables.inc: gen_vdpbench_tables.py
	python3 gen_vdpbench_tables.py > vdpbench_tables.inc

clean:
	rm -f vdpbench.bin vdpbench.lst vdpbench.symbols
	rm -f termbench.bin termbench.lst termbench.symbols

.PHONY: all clean
