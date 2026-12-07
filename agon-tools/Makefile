all: vdpbench.bin

vdpbench.bin: vdpbench.asm vdpbench_tables.inc
	ez80asm vdpbench.asm vdpbench.bin

vdpbench_tables.inc: gen_vdpbench_tables.py
	python3 gen_vdpbench_tables.py > vdpbench_tables.inc

clean:
	rm -f vdpbench.bin vdpbench.lst vdpbench.symbols

.PHONY: all clean
