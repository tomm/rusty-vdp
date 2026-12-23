; Shared by vdpbench.asm and termbench.asm: arithmetic, scores and the
; report. The including program defines the tests table, its texts
; (txt_header, txt_rule, txt_mode_score, txt_overall), the results file's name
; and messages (fname, msg_saved, msg_save_failed), print_z and the variables.

; 32-bit arithmetic: values in A:HL (A the top byte)

; A:HL *= C. Clobbers B, C, DE.
mul32_8:
	ld (m_lo),hl
	ld (m_hi),a
	ld hl,0
	xor a
	ld b,8
@l:
	add hl,hl
	adc a,a
	sla c
	jr nc,@next
	ld de,(m_lo)
	add hl,de
	ld d,a
	ld a,(m_hi)
	adc a,d
@next:
	djnz @l
	ret

; A:HL /= DE (DE < 65536): quotient in A:HL, remainder in BC.
div32:
	ld (divisor),de
	ld bc,0
	push af
	ld a,32
	ld (div_count),a
	pop af
@l:
	add hl,hl			; shift the dividend into the remainder
	adc a,a
	push hl
	ld hl,0
	adc hl,bc
	add hl,bc			; HL = 2 * remainder + bit
	ld de,(divisor)
	or a
	sbc hl,de
	jr c,@restore
	push hl
	pop bc
	pop hl
	inc hl				; quotient bit
	jr @next
@restore:
	add hl,de
	push hl
	pop bc
	pop hl
@next:
	push af
	ld a,(div_count)
	dec a
	ld (div_count),a
	jr z,@done
	pop af
	jr @l
@done:
	pop af
	ret

; HL = 256 * log2(A:HL) in 8.8 fixed point; 0 for 0. Clobbers A, B, DE.
log2_32:
	ld b,a
	or a
	jr nz,@nonzero
	ld de,0
	sbc hl,de			; carry is clear after OR
	ret z				; 0 -> 0
@nonzero:
	ld a,b
	ld b,31
@norm:
	bit 7,a
	jr nz,@top
	add hl,hl
	adc a,a
	dec b
	jr @norm
@top:
	add hl,hl
	adc a,a				; A = the 8 bits after the leading 1
	ld de,0
	ld e,a
	ld hl,log_table
	add hl,de
	ld e,(hl)
	ld hl,0
	ld h,b
	ld l,e
	ret

; A:HL = 2^(HL/256), HL in 8.8 fixed point below 32.0. Clobbers B, DE.
exp2_88:
	ld a,h
	ld (e_int),a
	ld de,0
	ld e,l
	ld hl,exp_table
	add hl,de
	add hl,de
	ld e,(hl)
	inc hl
	ld d,(hl)
	ex de,hl			; HL = 2^frac * 32768
	ld a,(e_int)
	cp 15
	jr c,@right
	sub 15
	ld b,a
	xor a
	inc b
	jr @chk
@left:
	add hl,hl
	adc a,a
@chk:
	djnz @left
	ret
@right:
	ld b,a
	ld a,15
	sub b
	ld b,a
@r:
	srl h
	rr l
	djnz @r
	xor a
	ret

; Geometric means: mode_scores[m] over each mode's tests, overall_score
; over every test.
compute_scores:
	ld hl,0
	ld (log_total),hl
	xor a
	ld (mode_idx),a
@mode:
	ld hl,0
	ld (log_sum),hl
	xor a
	ld (test_idx),a
@test:
	ld a,(mode_idx)
	ld b,a
	ld a,(test_idx)
	call result_addr
	ld hl,(iy+0)
	ld a,(iy+3)
	call log2_32
	ld de,(log_sum)
	add hl,de
	ld (log_sum),hl
	ld a,(test_idx)
	inc a
	ld (test_idx),a
	cp NTESTS
	jr nz,@test

	ld hl,(log_sum)
	ld de,(log_total)
	add hl,de
	ld (log_total),hl
	ld hl,(log_sum)
	xor a
	ld de,NTESTS
	call div32
	call exp2_88
	push af
	push hl
	ld hl,0
	ld a,(mode_idx)
	ld l,a
	add hl,hl
	add hl,hl
	ld de,mode_scores
	add hl,de
	push hl
	pop iy
	pop hl
	pop af
	ld (iy+0),hl
	ld (iy+3),a

	ld a,(mode_idx)
	inc a
	ld (mode_idx),a
	cp NMODES
	jp nz,@mode

	ld hl,(log_total)
	xor a
	ld de,NTESTS*NMODES
	call div32
	call exp2_88
	ld (overall_score),hl
	ld (overall_score+3),a
	ret

; ---------------------------------------------------------------------------
; The report, built in outbuf (IY the write pointer)

build_report:
	ld iy,outbuf
	ld hl,txt_header
	call put_str

	xor a
	ld (test_idx),a
@row:
	ld a,(test_idx)
	call test_entry
	ld hl,(hl)			; name
	ld c,NAME_WIDTH
	call put_padded
	xor a
	ld (mode_idx),a
@col:
	push iy
	ld a,(mode_idx)
	ld b,a
	ld a,(test_idx)
	call result_addr
	ld hl,(iy+0)
	ld a,(iy+3)
	pop iy
	ld c,COL_WIDTH
	call put_tenths
	ld a,(mode_idx)
	inc a
	ld (mode_idx),a
	cp NMODES
	jr nz,@col
	ld a,10
	call put_char
	ld a,(test_idx)
	inc a
	ld (test_idx),a
	cp NTESTS
	jr nz,@row

	ld hl,txt_rule
	call put_str
	ld hl,txt_mode_score
	ld c,NAME_WIDTH
	call put_padded
	ld ix,mode_scores
	ld b,NMODES
@score:
	push bc
	ld hl,(ix+0)
	ld a,(ix+3)
	ld c,COL_WIDTH
	call put_tenths
	lea ix,ix+4
	pop bc
	djnz @score
	ld a,10
	call put_char

	ld hl,txt_overall
	call put_str
	ld hl,(overall_score)
	ld a,(overall_score+3)
	ld c,0
	call put_tenths
	ld a,10
	call put_char
	ld (out_end),iy
	ret

put_char:
	ld (iy+0),a
	inc iy
	ret

; Zero-terminated string at HL.
put_str:
	ld a,(hl)
	or a
	ret z
	call put_char
	inc hl
	jr put_str

; Zero-terminated string at HL, padded with spaces to C characters.
put_padded:
	ld a,(hl)
	or a
	jr z,@pad
	call put_char
	inc hl
	dec c
	jr put_padded
@pad:
	ld a,c
	or a
	ret z
	bit 7,a
	ret nz
	ld a,' '
	call put_char
	dec c
	jr @pad

; A:HL tenths as "n.n", right-aligned in C characters.
put_tenths:
	ld (fmt_width),bc
	ld de,numbuf_end
	ld (fmt_p),de
	ld de,10
	call div32
	push af
	ld a,c
	add a,'0'
	call push_digit
	ld a,'.'
	call push_digit
	pop af
@digit:
	ld de,10
	call div32
	push af
	ld a,c
	add a,'0'
	call push_digit
	pop af
	or a
	jr nz,@digit
	push hl
	ld de,0
	sbc hl,de			; carry clear after OR
	pop hl
	jr nz,@digit

	ld hl,numbuf_end
	ld de,(fmt_p)
	or a
	sbc hl,de
	ld b,l				; digits
	ld a,(fmt_width)
	sub b
	jr c,@copy
	jr z,@copy
	ld c,a
@space:
	ld a,' '
	call put_char
	dec c
	jr nz,@space
@copy:
	ld hl,(fmt_p)
@c:
	ld a,(hl)
	call put_char
	inc hl
	djnz @c
	ret

push_digit:
	push hl
	ld hl,(fmt_p)
	dec hl
	ld (hl),a
	ld (fmt_p),hl
	pop hl
	ret

; Print the report, with CR before each LF.
print_report:
	ld hl,outbuf
@l:
	push hl
	ld de,(out_end)
	or a
	sbc hl,de
	pop hl
	ret nc
	ld a,(hl)
	cp 10
	jr nz,@c
	ld a,13
	rst.lil $10
	ld a,10
@c:
	rst.lil $10
	inc hl
	jr @l

; Write the report to the file fname, and say whether that worked.
save_report:
	ld hl,fname
	ld a,mos_del
	rst.lil $08			; fails harmlessly if it is not there
	ld hl,(out_end)
	ld de,outbuf
	or a
	sbc hl,de
	push hl
	pop bc
	ld hl,fname
	ld de,outbuf
	ld a,mos_save
	rst.lil $08
	or a
	ld hl,msg_saved
	jr z,@ok
	ld hl,msg_save_failed
@ok:
	jp print_z
