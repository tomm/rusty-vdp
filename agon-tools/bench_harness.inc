; Shared by vdpbench.asm and termbench.asm: finding test table entries and
; results, and waiting for the VDP. The including program defines the tests
; table, NTESTS and the variables.

; HL = address of test table entry A.
test_entry:
	ld hl,0
	ld l,a
	add hl,hl
	add hl,hl			; *4
	push hl
	pop de
	add hl,hl			; *8
	add hl,de			; *12
	ld de,tests
	add hl,de
	ret

; IY = results slot for mode B, test A. Clobbers A, DE, HL.
result_addr:
	ld hl,0
	ld l,a
	ld de,NTESTS
	inc b
	jr @chk
@add:
	add hl,de
@chk:
	djnz @add
	add hl,hl
	add hl,hl
	ld de,results
	add hl,de
	push hl
	pop iy
	ret

call_hl:
	jp (hl)

; Send VDU 23,0,&80,n and wait for MOS to store n in sysvar_gp: once it is
; there, the VDP has processed everything sent before.
vdp_sync:
	ld a,(sync_n)
	inc a
	ld (sync_n),a
	ld hl,seq_sync
	ld bc,3
	rst.lil $18
	ld a,(sync_n)
	rst.lil $10
	ld ix,(sysvars)
	ld hl,(ix+sv_time)
	ld (sync_t),hl
@wait:
	ld a,(sync_n)
	cp (ix+sv_gp)
	ret z
	ld hl,(ix+sv_time)
	ld de,(sync_t)
	or a
	sbc hl,de
	ld de,SYNC_TIMEOUT
	or a
	sbc hl,de
	jr c,@wait
	ret
