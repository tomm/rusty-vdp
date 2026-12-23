; Shared by vdpbench.asm and termbench.asm: pseudo-random numbers, the same
; sequence on every VDP (seed is reset before each test).

; HL = next 16-bit xorshift value (HLU = 0). Clobbers A.
rand16:
	ld hl,(seed)
	ld a,h
	rra
	ld a,l
	rra
	xor h
	ld h,a
	ld a,l
	rra
	ld a,h
	rra
	xor l
	ld l,a
	xor h
	ld h,a
	ld (seed),hl
	ret

; HL = random x in 0..319. Clobbers A, DE.
rand_x:
	call rand16
	ld a,h
	and 1
	ld h,a
	ld de,320
	or a
	sbc hl,de
	jr nc,rand_x
	add hl,de
	ret

; HL = random y in 0..239. Clobbers A, DE.
rand_y:
	call rand16
	ld h,0
	ld de,240
	or a
	sbc hl,de
	jr nc,rand_y
	add hl,de
	ret

; HL = random x, DE = random y. Clobbers A.
rand_xy:
	call rand_y
	push hl
	call rand_x
	pop de
	ret

; A = random radius/size in 1..64. Clobbers HL.
rand_r:
	call rand16
	ld a,l
	and 63
	inc a
	ret
