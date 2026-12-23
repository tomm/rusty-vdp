; termbench - Agon VDP terminal mode benchmark
;
; Runs every test in terminal mode (VDU 23,0,&FF) in each of the 640x240
; modes 6, 5, 4 and 3 (2, 4, 16 and 64 colours). FabGL's 8x8 font makes the
; terminal 80x30 in these modes.
;
; Each test repeats one operation (with pseudo-random positions and colours,
; the same sequence on every VDP) for TEST_TICKS ticks of sysvar_time, which
; MOS advances by 2 every vsync: 60 frames, 2 seconds at 60Hz. The clock is
; read again once the terminal has answered a query sent after the last
; operation, so the figures are operations completed per second.
;
; In terminal mode the VDP sends raw bytes, not the packets MOS understands,
; so MOS's UART0 interrupt handler is replaced with our own (uart0_isr) from
; the start of terminal mode to just before its end. MOS sends by polling, so
; that still works.
;
; Results are printed once terminal mode has ended, with the "printer" on
; (VDU 2), so they go to DBGSerial as well as to the screen, and written to
; termbench_results.txt. ESC (checked between tests) aborts.
;
; Exercised once a mode, but not timed: BEL and FabGL's sounds (agon-vdp
; allocates a sound generator for each). Not here: what depends on or changes
; the hardware attached (GPIO and ADC1 set-up and writes, mouse, keyboard
; LEDs), the delay (ESC _ Y), and keys.
;
; Assemble with ez80asm: ez80asm termbench.asm termbench.bin

	.assume adl=1
	.org $40000

	jp start

	.align $40
	.db "MOS"
	.db 0				; header version
	.db 1				; ADL executable

; ---------------------------------------------------------------------------
; Constants

mos_save:	equ $02
mos_del:	equ $05
mos_sysvars:	equ $08
mos_setintvector: equ $14

sv_time:	equ $00			; 4: +2 every vsync
sv_vdp_pflags:	equ $04			; bit 4: mode packet received
sv_scrMode:	equ $27
sv_gp:		equ $37

UART0_RBR:	equ $C0
UART0_LSR:	equ $C5
UART0_VECTOR:	equ $18

ESC:		equ 27
TEST_TICKS:	equ 120			; 60 vsyncs: 2s at 60Hz
SYNC_TIMEOUT:	equ 1200		; give up on a lost general poll after 10s
TERM_TIMEOUT:	equ 7200		; and on the terminal's reply after 60s
QUIT_TIMEOUT:	equ 600
POLL_TICKS:	equ 4			; ask again after 2 vsyncs
FONT_BUF:	equ 64201		; the digits in q_font must match
NMODES:		equ 4
ENTRY_SIZE:	equ 12			; name, setup, iter, teardown
NAME_WIDTH:	equ 28
COL_WIDTH:	equ 12
SEED:		equ $00ACE1

; ---------------------------------------------------------------------------
; Entry

start:
	push af
	push bc
	push de
	push ix
	push iy

	ld a,mos_sysvars
	rst.lil $08
	ld (sysvars),ix
	ld a,(ix+sv_scrMode)
	ld (orig_mode),a
	ld a,(ix+sv_gp)
	ld (sync_n),a

	ld hl,msg_start
	call print_z
	ld hl,q_font_make
	call send_seq

	xor a
	ld (mode_idx),a
@mode_loop:
	call run_mode
	jr c,@aborted
	ld a,(mode_idx)
	inc a
	ld (mode_idx),a
	cp NMODES
	jr nz,@mode_loop

	call restore_screen
	call compute_scores
	call build_report

	ld a,2				; printer on: DBGSerial too
	rst.lil $10
	call print_report
	ld a,3
	rst.lil $10
	call save_report
	jr @exit

@aborted:
	call restore_screen
	ld a,(failed)
	or a
	ld hl,msg_abort
	jr z,@why

	ld hl,msg_failed
	call print_z
	ld a,(test_idx)
	call test_entry
	ld hl,(hl)
	call print_z
	ld hl,msg_crlf
@why:
	call print_z

@exit:
	pop iy
	pop ix
	pop de
	pop bc
	pop af
	ld hl,0
	ret

; ---------------------------------------------------------------------------
; Running the tests

; Run every test in mode mode_list[mode_idx], in terminal mode. Carry set if
; ESC aborted, or the terminal stopped answering (failed is then set).
run_mode:
	ld hl,mode_list
	ld de,0
	ld a,(mode_idx)
	ld e,a
	add hl,de
	ld a,(hl)
	ld (cur_mode),a

	ld a,22
	rst.lil $10
	ld a,(cur_mode)
	rst.lil $10
	call term_start

	xor a
	ld (test_idx),a
@test_loop:
	ld a,(esc_count)
	or a
	jr nz,@stop
	call run_test
	ld a,(failed)
	or a
	jr nz,@stop

	ld a,(test_idx)
	inc a
	ld (test_idx),a
	cp NTESTS
	jr nz,@test_loop

	call term_stop
	or a
	ret

@stop:
	call term_stop
	scf
	ret

; Run test test_idx in the current mode and store its rate in tenths of an
; operation per second.
run_test:
	ld a,(test_idx)
	call test_entry			; HL = table entry
	ld de,(hl)
	ld (name_ptr),de
	inc hl
	inc hl
	inc hl
	ld de,(hl)
	ld (setup_ptr),de
	inc hl
	inc hl
	inc hl
	ld de,(hl)
	ld (iter_ptr),de
	inc hl
	inc hl
	inc hl
	ld de,(hl)
	ld (teardown_ptr),de

	call prepare
	ld hl,(setup_ptr)
	call send_seq

	call term_sync
	ld a,(failed)
	or a
	ret nz

	ld ix,(sysvars)
	ld hl,(ix+sv_time)
	ld (t_start),hl
	ld hl,0
	ld (count),hl

@loop:
	ld iy,opbuf
	ld hl,(iter_ptr)
	call call_hl
	call flush
	ld a,(failed)
	or a
	ret nz

	ld hl,(count)
	inc hl
	ld (count),hl
	ld ix,(sysvars)
	ld hl,(ix+sv_time)
	ld de,(t_start)
	or a
	sbc hl,de
	ld de,TEST_TICKS
	or a
	sbc hl,de
	jr c,@loop

	call term_sync			; wait for the terminal to catch up
	ld a,(failed)
	or a
	ret nz

	ld ix,(sysvars)
	ld hl,(ix+sv_time)
	ld de,(t_start)
	or a
	sbc hl,de
	ld (elapsed),hl

	ld hl,(teardown_ptr)
	call send_seq

	; tenths/s = count * 10 * 120 / elapsed ticks (120 ticks a second)
	ld hl,(count)
	xor a
	ld c,120
	call mul32_8
	ld c,10
	call mul32_8
	ld de,(elapsed)
	call div32
	push af
	push hl
	ld a,(mode_idx)
	ld b,a
	ld a,(test_idx)
	call result_addr		; IY = slot
	pop hl
	pop af
	ld (iy+0),hl
	ld (iy+3),a
	ret

; Common state before each test: the terminal reset (ESC c), every cell of
; the screen filled with text, and the test's name at the top.
prepare:
	ld hl,q_reset
	call send_seq
	ld b,30
@row:
	push bc
	ld hl,str_line
	ld bc,80
	rst.lil $18
	pop bc
	djnz @row

	ld hl,q_title
	call send_seq
	ld hl,(name_ptr)
	call print_z
	ld hl,q_title_end
	call send_seq

	ld hl,SEED
	ld (seed),hl
	xor a
	ld (type_n),a
	ret

	include "bench_harness.inc"

; Back to the mode we started in, and our font gone.
restore_screen:
	ld a,22
	rst.lil $10
	ld a,(orig_mode)
	rst.lil $10
	ld hl,q_font_free
	call send_seq
	jp vdp_sync

; ---------------------------------------------------------------------------
; Terminal mode

; Start terminal mode on the current screen, its replies coming to us.
term_start:
	call vdp_sync			; no packets left on their way to MOS
	xor a
	ld (esc_count),a
	ld (rx_prev),a

	ld hl,uart0_isr
	call set_uart0_vector
	ld (mos_vector),hl

	ld hl,q_term_on
	jp send_seq

; End terminal mode. The VDP sets the mode again, and tells MOS: anything
; sent before then could still go to the terminal.
term_stop:
	ld hl,(mos_vector)
	call set_uart0_vector

	ld ix,(sysvars)
	res 4,(ix+sv_vdp_pflags)
	ld hl,q_term_off
	call send_seq

	ld ix,(sysvars)
	ld hl,(ix+sv_time)
	ld (sync_t),hl
@wait:
	bit 4,(ix+sv_vdp_pflags)
	jp nz,vdp_sync
	ld hl,(ix+sv_time)
	ld de,(sync_t)
	or a
	sbc hl,de
	ld de,QUIT_TIMEOUT
	or a
	sbc hl,de
	jr c,@wait
	jp vdp_sync

; HL = new UART0 interrupt handler. Returns HL = the old one.
set_uart0_vector:
	ld e,UART0_VECTOR
	ld a,mos_setintvector
	di
	rst.lil $08
	ei
	ret

; Bytes from the VDP. got is set when want_byte comes just after want_prev.
; esc_count counts ESC keys: ESCs, but not those that start (or end) one of
; the terminal's own replies or keys.
uart0_isr:
	di
	push af
	push bc
	push hl
@next:
	in0 a,(UART0_LSR)
	bit 0,a
	jr z,@done

	in0 a,(UART0_RBR)
	ld c,a
	ld a,(rx_prev)
	ld b,a
	ld a,c
	ld (rx_prev),a

	ld hl,want_byte
	cp (hl)
	jr nz,@no_match
	ld a,b
	inc hl				; want_prev
	cp (hl)
	jr nz,@no_match
	inc hl				; got
	ld (hl),1
@no_match:
	ld hl,esc_count
	ld a,b
	cp ESC
	jr nz,@not_after_esc
	ld a,c
	cp '['
	jr z,@reply
	cp 'P'
	jr z,@reply
	cp 'O'
	jr z,@reply
	cp '/'
	jr z,@reply
	cp $5C				; ESC \ ends a DCS
	jr nz,@not_after_esc
@reply:
	dec (hl)
@not_after_esc:
	ld a,c
	cp ESC
	jr nz,@next
	inc (hl)
	jr @next

@done:
	pop hl
	pop bc
	pop af
	ei
	reti.l

; Wait for the terminal to take everything sent before: move the cursor to a
; column that differs each time, on the bottom row, delete a character, and
; ask where the cursor is. agon-vdp's terminal queues what it draws, and would
; answer before it is all on the screen; that delete (FabGL's multi-line one)
; waits for the queue to empty.
;
; FabGL's sequences work whatever terminal it is emulating. The columns, 28 to
; 35, are on every screen (the row is cut to the last), are not the ESC or $
; those sequences are made of, and no other query is answered with $ and one
; of them. Sets failed if no answer comes. IY = opbuf after.
term_sync:
	ld a,(term_n)
	inc a
	and 7
	ld (term_n),a
	add a,28
	ld (sync_col),a
	ld b,'$'
	call expect

	ld iy,opbuf
	ld hl,q_goto
	call put_seq
	ld a,(sync_col)
	call put_char
	ld hl,q_where
	call put_seq
	call flush

@wait:
	ld a,(got)
	or a
	ret nz
	ld de,TERM_TIMEOUT
	call timed_out
	jr c,@wait
	ld a,1
	ld (failed),a
	ret

; Expect B then A from the VDP, and start the time-out.
expect:
	ld hl,0
	ld h,b
	ld l,a
	di
	ld (want_byte),hl		; want_byte, want_prev, and got = 0
	ei
	ld ix,(sysvars)
	ld hl,(ix+sv_time)
	ld (sync_t),hl
	ret

; Carry clear if DE ticks have passed since sync_t.
timed_out:
	push de
	ld ix,(sysvars)
	ld hl,(ix+sv_time)
	ld de,(sync_t)
	or a
	sbc hl,de
	pop de
	or a
	sbc hl,de
	ret

; ---------------------------------------------------------------------------
; Building operations: IY is where the next byte goes, from opbuf

; Send what has been put in opbuf, and start again.
flush:
	push iy
	pop hl
	ld de,opbuf
	or a
	sbc hl,de
	ret z
	push hl
	pop bc
	ld hl,opbuf
	rst.lil $18
	ld iy,opbuf
	ret

; Send the sequence at HL: a 24-bit length, then that many bytes.
send_seq:
	ld bc,(hl)
	inc hl
	inc hl
	inc hl
	push hl
	ld hl,0
	or a
	sbc hl,bc
	pop hl
	ret z				; empty (BC = 0 would mean zero-terminated)
	rst.lil $18
	ret

; Put the (not empty) sequence at HL. Clobbers BC, DE, HL.
put_seq:
	ld bc,(hl)
	inc hl
	inc hl
	inc hl
	push iy
	pop de
	ldir
	push de
	pop iy
	ret

; A, or HL (0-999), in decimal. Clobbers A, BC, D, HL.
put_num_a:
	ld hl,0
	ld l,a
put_num:
	ld d,0				; no digits yet
	ld bc,-100
	call @digit
	ld bc,-10
	call @digit
	ld a,l
	add a,'0'
	jp put_char
@digit:
	ld a,'0'-1
@sub:
	inc a
	add hl,bc
	jr c,@sub
	sbc hl,bc			; carry is clear
	cp '0'
	jr nz,@put
	bit 0,d
	ret z				; a leading zero
@put:
	ld d,1
	jp put_char

; ESC [ row ; column H: row 1-32 (past 30 is the last), column 1-64.
put_cup:
	ld hl,str_csi
	call put_str
	call rand16
	push hl
	ld a,h
	and 31
	inc a
	call put_num_a
	ld a,';'
	call put_char
	pop hl
	ld a,l
	and 63
	inc a
	call put_num_a
	ld a,'H'
	jp put_char

; Row and column as VT52's and the ADM-3A's cursor addressing: two bytes from
; 32 up.
put_row_col:
	call rand16
	push hl
	ld a,h
	and 31
	add a,32
	call put_char
	pop hl
	ld a,l
	and 63
	add a,32
	jp put_char

; A random "x;y" on the screen: x in 0..639, y in 0..239.
put_xy:
	call rand16
	ld a,h
	and 3
	ld h,a
	ld de,640
	or a
	sbc hl,de
	jr nc,put_xy
	add hl,de
	call put_num
	ld a,';'
	call put_char
	call rand_y
	jp put_num

put_semi_xy:
	ld a,';'
	call put_char
	jp put_xy

; A random "r;g;b".
put_rgb:
	call put_byte
	ld a,';'
	call put_char
	call put_byte
	ld a,';'
	call put_char
put_byte:
	call rand16
	ld a,l
	jp put_num_a

put_end:
	ld a,'$'
	jp put_char

; ESC _ G PEN and BRUSH, in random colours.
put_pen:
	ld hl,str_pen
	jr put_colour
put_brush:
	ld hl,str_brush
put_colour:
	call put_str
	call put_rgb
	jr put_end

; ---------------------------------------------------------------------------
; Tests: one operation each, put in opbuf

; Move the cursor to a random position, then a fixed sequence.
	macro at_random SEQ_ARG
	call put_cup
	ld hl,SEQ_ARG
	jp put_seq
	endmacro

; A fixed sequence.
	macro fixed SEQ_ARG
	ld hl,SEQ_ARG
	jp put_seq
	endmacro

it_text:	at_random q_text
it_lines:	fixed q_line
it_wrap:	fixed q_wrap
it_styles:	at_random q_styles
it_dec:		at_random q_dec
it_insert:	at_random q_insert
it_tabs:	at_random q_tabs
it_moves:	at_random q_moves
it_ed_all:	fixed q_ed_all
it_ed_part:	at_random q_ed_part
it_el:		at_random q_el
it_sel_erase:	at_random q_sel_erase
it_chars:	at_random q_chars
it_ins_lines:	at_random q_ins_lines
it_region:	fixed q_region
it_pan:		fixed q_pan
it_decaln:	fixed q_decaln
it_alt:		fixed q_alt
it_reverse:	fixed q_reverse
it_modes:	fixed q_modes
it_reset:	fixed q_reset
it_deccolm:	fixed q_deccolm
it_fab_text:	fixed q_fab_text
it_fab_edit:	fixed q_fab_edit
it_fab_clear:	fixed q_fab_clear
it_fab_scroll:	fixed q_fab_scroll
it_font:	fixed q_font

; Four lines from a random row: double height top and bottom, double width,
; and back to normal.
it_double:
	ld hl,str_csi
	call put_str
	call rand16
	ld a,l
	and 31
	inc a
	call put_num_a
	ld hl,q_double
	jp put_seq

; Eight pairs of characters, each pair in new colours: classic and bright.
it_sgr16:
	call put_cup
	ld b,8
@l:
	push bc
	ld hl,str_csi
	call put_str
	call rand16
	push hl
	ld a,l
	bit 3,a
	ld a,'3'
	jr z,@fg
	ld a,'9'
@fg:
	call put_char
	ld a,l
	and 7
	add a,'0'
	call put_char
	ld a,';'
	call put_char

	pop hl
	bit 3,h
	ld a,'4'
	jr z,@bg
	ld a,'1'
	call put_char
	ld a,'0'
@bg:
	call put_char
	ld a,h
	and 7
	add a,'0'
	call put_char
	ld hl,str_m_pair
	call put_str
	pop bc
	djnz @l
	ret

; The same in 256 colours and true colour.
it_sgr256:
	call put_cup
	ld b,8
@l:
	push bc
	ld hl,str_fg256
	call put_str
	call put_byte
	ld hl,str_bg256
	call put_str
	call put_byte
	ld hl,str_m_pair
	call put_str
	pop bc
	djnz @l
	ret

it_true:
	call put_cup
	ld b,8
@l:
	push bc
	ld hl,str_fgtrue
	call put_str
	call put_rgb
	ld hl,str_bgtrue
	call put_str
	call put_rgb
	ld hl,str_m_pair
	call put_str
	pop bc
	djnz @l
	ret

; DECSC, move, DECRC; and with mode 1048.
it_save:
	ld hl,q_save
	call put_seq
	call put_cup
	ld hl,q_restore
	jp put_seq

; Every query, and their replies: a round trip.
it_reports:
	ld hl,q_reports
	call put_seq
	call flush
	jp term_sync

; Suspend the terminal, print from the VDU processor, resume, and print in
; the terminal again. agon-vdp's terminal takes its input on a task of its
; own, so what follows the suspend may still go to the terminal: ask for a
; general poll until the VDU processor answers. What the terminal gets of
; those prints as text.
it_suspend:
	ld hl,q_suspend
	call put_seq

	ld a,(poll_n)
	inc a
	and 31
	ld (poll_n),a
	add a,$A0
	ld (poll_byte),a
	ld b,1				; the packet's length
	call expect

@ask:
	ld hl,seq_sync
	ld b,3
@copy:
	ld a,(hl)
	call put_char
	inc hl
	djnz @copy
	ld a,(poll_byte)
	call put_char
	call flush

	ld ix,(sysvars)
	ld a,(ix+sv_time)
	ld c,a
@wait:
	ld a,(got)
	or a
	jr nz,@answered
	ld a,(ix+sv_time)
	sub c
	cp POLL_TICKS
	jr c,@wait

	ld de,SYNC_TIMEOUT
	call timed_out
	jr c,@ask
	ld a,1
	ld (failed),a
	ret

@answered:
	ld hl,q_resume
	jp put_seq

it_vt52:
	ld hl,str_vt52_goto
	call put_str
	call put_row_col
	ld hl,q_vt52
	jp put_seq

it_adm3a:
	ld hl,str_adm3a_goto
	call put_str
	call put_row_col
	ld hl,q_adm3a
	jp put_seq

; The next emulated terminal, of types 0 to 8.
it_types:
	ld a,(type_n)
	inc a
	cp 9
	jr c,@set
	xor a
@set:
	ld (type_n),a
	ld hl,str_type
	call put_str
	ld a,(type_n)
	call put_char
	ld hl,q_type_end
	jp put_seq

it_pixels:
	call put_pen
	ld b,4
@l:
	push bc
	ld hl,str_pixel
	call put_str
	call put_xy
	call put_end
	pop bc
	djnz @l
	ret

it_gline:
	call put_pen
	ld hl,str_gline
	call put_str
	call put_xy
	call put_semi_xy
	jp put_end

it_rect:
	call put_pen
	ld hl,str_rect
	jr box
it_fillrect:
	call put_brush
	ld hl,str_fillrect
box:
	call put_str
	call put_xy
	call put_semi_xy
	jp put_end

it_ellipse:
	call put_pen
	ld hl,str_ellipse
	jr oval
it_fillellipse:
	call put_brush
	ld hl,str_fillellipse
oval:
	call put_str
	call put_xy
	call @size
	call @size
	jp put_end
@size:
	ld a,';'
	call put_char
	call rand_r
	jp put_num_a

it_path:
	call put_pen
	ld hl,str_path
	jr polygon
it_fillpath:
	call put_brush
	ld hl,str_fillpath
polygon:
	call put_str
	call put_xy
	call put_semi_xy
	call put_semi_xy
	call put_semi_xy
	jp put_end

; Move one of the eight sprites.
it_sprites:
	ld hl,str_sprite_set
	call put_str
	call rand16
	ld a,l
	and 7
	add a,'0'
	call put_char
	ld hl,str_sprite_show
	call put_str
	call put_xy
	jp put_end

	include "bench_rand.inc"

; ---------------------------------------------------------------------------
; Arithmetic, scores and the report

	include "bench_report.inc"

; Print the zero-terminated string at HL.
print_z:
	ld bc,0
	xor a
	rst.lil $18
	ret

; ---------------------------------------------------------------------------
; Data

mode_list:	.db 6, 5, 4, 3

; name, setup, operation, teardown
tests:
	.dl n_text, q_none, it_text, q_none
	.dl n_lines, q_none, it_lines, q_none
	.dl n_wrap, q_none, it_wrap, q_none
	.dl n_sgr16, q_none, it_sgr16, q_none
	.dl n_sgr256, q_none, it_sgr256, q_none
	.dl n_true, q_none, it_true, q_none
	.dl n_styles, q_none, it_styles, q_none
	.dl n_double, q_none, it_double, q_none
	.dl n_dec, q_none, it_dec, q_none
	.dl n_insert, q_none, it_insert, q_none
	.dl n_tabs, q_none, it_tabs, q_none
	.dl n_moves, q_none, it_moves, q_none
	.dl n_save, q_none, it_save, q_none
	.dl n_ed_all, q_none, it_ed_all, q_none
	.dl n_ed_part, q_none, it_ed_part, q_none
	.dl n_el, q_none, it_el, q_none
	.dl n_sel_erase, q_none, it_sel_erase, q_none
	.dl n_chars, q_none, it_chars, q_none
	.dl n_ins_lines, q_none, it_ins_lines, q_none
	.dl n_region, q_region_set, it_region, q_region_off
	.dl n_pan, q_none, it_pan, q_none
	.dl n_decaln, q_none, it_decaln, q_none
	.dl n_alt, q_none, it_alt, q_none
	.dl n_reverse, q_none, it_reverse, q_none
	.dl n_modes, q_none, it_modes, q_none
	.dl n_reports, q_none, it_reports, q_none
	.dl n_suspend, q_none, it_suspend, q_none
	.dl n_vt52, q_vt52_on, it_vt52, q_vt52_off
	.dl n_adm3a, q_adm3a_on, it_adm3a, q_type_ansi
	.dl n_types, q_none, it_types, q_type_ansi
	.dl n_fab_text, q_none, it_fab_text, q_none
	.dl n_fab_edit, q_none, it_fab_edit, q_none
	.dl n_fab_clear, q_none, it_fab_clear, q_none
	.dl n_pixels, q_none, it_pixels, q_none
	.dl n_gline, q_none, it_gline, q_none
	.dl n_thick, q_thick, it_gline, q_thin
	.dl n_rect, q_none, it_rect, q_none
	.dl n_fillrect, q_none, it_fillrect, q_none
	.dl n_ellipse, q_none, it_ellipse, q_none
	.dl n_fillellipse, q_none, it_fillellipse, q_none
	.dl n_path, q_none, it_path, q_none
	.dl n_fillpath, q_none, it_fillpath, q_none
	.dl n_fab_scroll, q_none, it_fab_scroll, q_none
	.dl n_sprites, q_sprites_make, it_sprites, q_sprites_free
	.dl n_font, q_none, it_font, q_font_80
	.dl n_reset, q_none, it_reset, q_none
	; Last: 132 columns leave the terminal at most 25 rows.
	.dl n_deccolm, q_deccolm_on, it_deccolm, q_none
tests_end:
NTESTS:		equ 47			; entries in tests

n_text:		.asciz "Text: 64 chars at CUP"
n_lines:	.asciz "Text: 78 char line, scroll"
n_wrap:		.asciz "Text: 160 chars, wrapping"
n_sgr16:	.asciz "SGR: 8x 16 colours"
n_sgr256:	.asciz "SGR: 8x 256 colours *"
n_true:		.asciz "SGR: 8x true colour *"
n_styles:	.asciz "SGR: 8 styles"
n_double:	.asciz "Double width/height lines"
n_dec:		.asciz "DEC line drawing"
n_insert:	.asciz "Insert mode, 8 chars"
n_tabs:		.asciz "Tabs, tab stops, BS, CR"
n_moves:	.asciz "Cursor movement, 9 moves"
n_save:		.asciz "Save + restore cursor x2"
n_ed_all:	.asciz "Erase screen"
n_ed_part:	.asciz "Erase below + above cursor"
n_el:		.asciz "Erase in line x4"
n_sel_erase:	.asciz "Selective erase"
n_chars:	.asciz "Insert + delete chars"
n_ins_lines:	.asciz "Insert + delete lines"
n_region:	.asciz "Scrolling region up + down"
n_pan:		.asciz "Scroll up + down (SU, SD)"
n_decaln:	.asciz "Fill with E (DECALN)"
n_alt:		.asciz "Alternate screen + back"
n_reverse:	.asciz "Reverse video + back"
n_modes:	.asciz "Set + reset 13 modes"
n_reports:	.asciz "11 reports, round trip"
n_suspend:	.asciz "Suspend, VDU text, resume"
n_vt52:		.asciz "VT52 mode"
n_adm3a:	.asciz "ADM-3A emulation"
n_types:	.asciz "Terminal type change"
n_fab_text:	.asciz "FabGL: cursor, colour, text"
n_fab_edit:	.asciz "FabGL: insert/delete 160"
n_fab_clear:	.asciz "FabGL: clear x2"
n_pixels:	.asciz "FabGL: 4 pixels"
n_gline:	.asciz "FabGL: lines"
n_thick:	.asciz "FabGL: lines 4px thick"
n_rect:		.asciz "FabGL: rectangles"
n_fillrect:	.asciz "FabGL: filled rectangles"
n_ellipse:	.asciz "FabGL: ellipses <=64"
n_fillellipse:	.asciz "FabGL: filled ellipses <=64"
n_path:		.asciz "FabGL: paths, 4 points"
n_fillpath:	.asciz "FabGL: filled paths"
n_fab_scroll:	.asciz "FabGL: scroll x and y"
n_sprites:	.asciz "FabGL: sprite move"
n_font:		.asciz "Load 8x8 font + text"
n_reset:	.asciz "Reset (RIS)"
n_deccolm:	.asciz "132 columns + back"

; Pieces of sequences, zero-terminated.
str_csi:	.asciz ESC, "["
str_m_pair:	.asciz "mAg"
str_fg256:	.asciz ESC, "[38;5;"
str_bg256:	.asciz ";48;5;"
str_fgtrue:	.asciz ESC, "[38;2;"
str_bgtrue:	.asciz ";48;2;"
str_vt52_goto:	.asciz ESC, "Y"
str_adm3a_goto:	.asciz ESC, "="
str_type:	.asciz ESC, "_k"
str_pen:	.asciz ESC, "_GPEN"
str_brush:	.asciz ESC, "_GBRUSH"
str_pixel:	.asciz ESC, "_GPIXEL"
str_gline:	.asciz ESC, "_GLINE"
str_rect:	.asciz ESC, "_GRECT"
str_fillrect:	.asciz ESC, "_GFILLRECT"
str_ellipse:	.asciz ESC, "_GELLIPSE"
str_fillellipse: .asciz ESC, "_GFILLELLIPSE"
str_path:	.asciz ESC, "_GPATH"
str_fillpath:	.asciz ESC, "_GFILLPATH"
str_sprite_set:	.asciz ESC, "_GSPRITESET"
str_sprite_show: .asciz ";V;0;"

str_line:	.db "The quick brown fox jumps over the lazy dog. "
		.db "0123456789 ABCDEFGHIJKLMNOPQRSTUVWX"

seq_sync:	.db 23, 0, $80

; Sequences: a length (from the q_ label to its e_ label, without itself),
; then the bytes.
q_none:		.dl 0

; The 8x8 system font, copied to a buffer and made a font.
q_font_make:	.dl e_font_make-q_font_make-3
		.db 23, 0, $95, 5, FONT_BUF & $FF, FONT_BUF >> 8
		.db 23, 0, $95, 1, FONT_BUF & $FF, FONT_BUF >> 8, 8, 8, 8, 0
e_font_make:
q_font_free:	.dl e_font_free-q_font_free-3
		.db 23, 0, $95, 4, FONT_BUF & $FF, FONT_BUF >> 8
		.db 23, 0, $A0, FONT_BUF & $FF, FONT_BUF >> 8, 2
e_font_free:

; Terminal mode on, then the sounds: BEL, and a short quiet square wave.
q_term_on:	.dl e_term_on-q_term_on-3
		.db 23, 0, $FF, 7, ESC, "_S1;440;50;20$"
e_term_on:
q_term_off:	.dl e_term_off-q_term_off-3
		.db ESC, "_#Q!$"
e_term_off:

q_reset:	.dl e_reset-q_reset-3
		.db ESC, "c"
e_reset:
q_title:	.dl e_title-q_title-3
		.db ESC, "[H", ESC, "[7m "
e_title:
q_title_end:	.dl e_title_end-q_title_end-3
		.db " ", ESC, "[m"
e_title_end:

; term_sync: ESC _ d column row $, then ESC _ f 1 $, then ESC _ a $.
q_goto:		.dl e_goto-q_goto-3
		.db ESC, "_d"
e_goto:
q_where:	.dl e_where-q_where-3
		.db 40, "$", ESC, "_f", 1, 0, "$", ESC, "_a$"
e_where:

q_text:		.dl e_text-q_text-3
		.db "The quick brown fox jumps over the lazy dog. 0123456789 ABCDEFGH"
e_text:
q_line:		.dl e_line-q_line-3
		.db 13, 10, "The quick brown fox jumps over the lazy dog. "
		.db "0123456789 ABCDEFGHIJKLMNOPQRSTUV"
e_line:
q_wrap:		.dl e_wrap-q_wrap-3
		.db "The quick brown fox jumps over the lazy dog. "
		.db "0123456789 ABCDEFGHIJKLMNOPQRSTUVWX"
		.db "the quick brown fox jumps over the lazy dog. "
		.db "9876543210 abcdefghijklmnopqrstuvwx"
e_wrap:

; Bold, faint, italic, underline, blink, inverse, hidden, and four at once.
q_styles:	.dl e_styles-q_styles-3
		.db ESC, "[1mbo", ESC, "[0;2mfa", ESC, "[0;3mit", ESC, "[0;4mun"
		.db ESC, "[0;5mbl", ESC, "[0;7min", ESC, "[0;8mhi", ESC, "[0;1;3;4;7mal"
		.db ESC, "[22;23;24;27mno", ESC, "[m"
e_styles:
q_double:	.dl e_double-q_double-3
		.db ";1H", ESC, "#3Double height", 13, 10
		.db ESC, "#4Double height", 13, 10
		.db ESC, "#6Double width", 13, 10
		.db ESC, "#5Normal width"
e_double:

; In G0, then in G1 (SO and SI).
q_dec:		.dl e_dec-q_dec-3
		.db ESC, "(0lqqqwqqqk", ESC, "(B", ESC, ")0", 14, "x aaa `~ x", 15
e_dec:
q_insert:	.dl e_insert-q_insert-3
		.db ESC, "[4hInserted", ESC, "[4l"
e_insert:
; Clear all stops, set two, use them, clear one, use the other.
q_tabs:		.dl e_tabs-q_tabs-3
		.db ESC, "[3g", ESC, "[20G", ESC, "H", ESC, "[60G", ESC, "H", 13
		.db 9, "a", 9, "b", 8, 8, "c", ESC, "[20G", ESC, "[g", 13, 9, "d", 13
e_tabs:
; CUU, CUD, CUF, CUB, CHA, VPA, HVP, NEL, RI.
q_moves:	.dl e_moves-q_moves-3
		.db ESC, "[3A", ESC, "[2B", ESC, "[9C", ESC, "[4D", ESC, "[30G"
		.db ESC, "[12d", ESC, "[20;40f", ESC, "E", ESC, "M"
e_moves:
q_save:		.dl e_save-q_save-3
		.db ESC, "7", ESC, "[?1048h"
e_save:
q_restore:	.dl e_restore-q_restore-3
		.db "x", ESC, "[?1048l", ESC, "8"
e_restore:

q_ed_all:	.dl e_ed_all-q_ed_all-3
		.db ESC, "[44m", ESC, "[2J", ESC, "[41m", ESC, "[2J"
e_ed_all:
q_ed_part:	.dl e_ed_part-q_ed_part-3
		.db ESC, "[42m", ESC, "[J", ESC, "[45m", ESC, "[1J"
e_ed_part:
q_el:		.dl e_el-q_el-3
		.db ESC, "[41m", ESC, "[K", ESC, "[42m", ESC, "[1K"
		.db ESC, "[44m", ESC, "[2K", ESC, "[45m", ESC, "[8X"
e_el:
; DECSCA, then DECSEL and DECSED's start of line and of screen.
q_sel_erase:	.dl e_sel_erase-q_sel_erase-3
		.db ESC, "[1", 34, "qPROT", ESC, "[0", 34, "qtext"
		.db ESC, "[?1K", ESC, "[?K", ESC, "[?1J"
e_sel_erase:
q_chars:	.dl e_chars-q_chars-3
		.db ESC, "[4@four", ESC, "[8P"
e_chars:
q_ins_lines:	.dl e_ins_lines-q_ins_lines-3
		.db ESC, "[2Lnew", ESC, "[3M"
e_ins_lines:

q_region_set:	.dl e_region_set-q_region_set-3
		.db ESC, "[10;25r"
e_region_set:
q_region:	.dl e_region-q_region-3
		.db ESC, "[25;1H", 10, "Scrolled up", ESC, "[10;1H", ESC, "MDown"
		.db ESC, "[25;1H", ESC, "DIndex"
e_region:
q_region_off:	.dl e_region_off-q_region_off-3
		.db ESC, "[r"
e_region_off:
q_pan:		.dl e_pan-q_pan-3
		.db ESC, "[2S", ESC, "[Hup", ESC, "[3T", ESC, "[Hdown"
e_pan:
q_decaln:	.dl e_decaln-q_decaln-3
		.db ESC, "#8"
e_decaln:
q_alt:		.dl e_alt-q_alt-3
		.db ESC, "[?1049h", ESC, "[HAlternate", ESC, "[?1049l"
e_alt:
q_reverse:	.dl e_reverse-q_reverse-3
		.db ESC, "[?5h", ESC, "[?5l"
e_reverse:

; Cursor keys, cursor blink and visibility, smooth scrolling, origin, wrap,
; repeat, reverse wrap, backarrow, insert, new line, FabGL sequences, keypad;
; then the cursor's style, a window title (ignored) and 7-bit controls.
q_modes:	.dl e_modes-q_modes-3
		.db ESC, "[?1h", ESC, "[?1l", ESC, "[?12l", ESC, "[?12h"
		.db ESC, "[?25l", ESC, "[?25h", ESC, "[?4h", ESC, "[?4l"
		.db ESC, "[?6h", ESC, "[?6l", ESC, "[?7l", ESC, "[?7h"
		.db ESC, "[?8l", ESC, "[?8h", ESC, "[?45h", ESC, "[?45l"
		.db ESC, "[?67h", ESC, "[?67l", ESC, "[4h", ESC, "[4l"
		.db ESC, "[20h", ESC, "[20l", ESC, "[?7999h", ESC, "[?7999l"
		.db ESC, "=", ESC, ">", ESC, "[2 q", ESC, "[0 q"
		.db ESC, "]0;title", 7, ESC, " F"
e_modes:

; From the home position, so that no answer looks like term_sync's: DSR 5 and
; 6, DA, DECID, DECSCL, FabGL's cursor position, column and row, a key's
; state, a character put with its reply, and a GPIO.
q_reports:	.dl e_reports-q_reports-3
		.db ESC, "[H", ESC, "[5n", ESC, "[6n", ESC, "[c", ESC, "Z"
		.db ESC, "P$q", 34, "p", ESC, $5C
		.db ESC, "_a$", ESC, "_b$", ESC, "_c$", ESC, "_K", 1, "$"
		.db ESC, "_iQ$", ESC, "_R36$"
e_reports:

q_suspend:	.dl e_suspend-q_suspend-3
		.db ESC, "_#S!$"
e_suspend:
q_resume:	.dl e_resume-q_resume-3
		.db 31, 4, 4, "From the VDU", 23, 0, $FF
		.db ESC, "[m", ESC, "[8;30HTerminal again"
e_resume:

q_vt52_on:	.dl e_vt52_on-q_vt52_on-3
		.db ESC, "[?2l"
e_vt52_on:
q_vt52:		.dl e_vt52-q_vt52-3
		.db "VT52 text", ESC, "A", ESC, "B", ESC, "C", ESC, "D", ESC, "K"
		.db ESC, "Fqqqq", ESC, "G", ESC, "H", ESC, "Itop"
e_vt52:
q_vt52_off:	.dl e_vt52_off-q_vt52_off-3
		.db ESC, "<", ESC, "[64;1", 34, "p"	; back to VT400 too
e_vt52_off:

; ESC _ k type $. agon-vdp translates bytes as they arrive, but its terminal
; changes the type on another task, so NULs (ignored) follow, in case the next
; sequence is split between the two.
q_adm3a_on:	.dl e_adm3a_on-q_adm3a_on-3
		.db ESC, "_k", 1, "$"
		.db 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
		.db 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
e_adm3a_on:
q_type_ansi:	.dl e_type_ansi-q_type_ansi-3
		.db ESC, "_k", 0, "$"
		.db 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
		.db 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
e_type_ansi:
q_type_end:	.dl e_type_end-q_type_end-3
		.db "$"
		.db 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
		.db 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
e_type_end:
; Reverse, normal, underline; left, up, right; clear to the end of the line.
q_adm3a:	.dl e_adm3a-q_adm3a-3
		.db "ADM", ESC, "G4rev", ESC, "G0norm", ESC, "G8und", ESC, "G0"
		.db 8, 8, 11, 12, 24
e_adm3a:

; Cursor off, move (binary, then text), colours, bold on and off, left and
; right, cursor on.
q_fab_text:	.dl e_fab_text-q_fab_text-3
		.db ESC, "_E0$", ESC, "_d", 10, 5, "$", ESC, "_l", 11, "$"
		.db ESC, "_m", 4, "$", ESC, "_n", 0, 1, "$bold", ESC, "_n", 0, 0, "$"
		.db ESC, "_F20;8$", ESC, "_g", 5, 0, "$", ESC, "_h", 9, 0, "$text"
		.db ESC, "_l", 15, "$", ESC, "_m", 0, "$", ESC, "_E1$"
e_fab_text:
; Insert and delete at the fifth row, moving 160 characters.
q_fab_edit:	.dl e_fab_edit-q_fab_edit-3
		.db ESC, "_d", 10, 5, "$", ESC, "_e", 160, 0, "$i"
		.db ESC, "_f", 160, 0, "$"
e_fab_edit:
q_fab_clear:	.dl e_fab_clear-q_fab_clear-3
		.db ESC, "_B$", ESC, "_GBRUSH0;0;255$", ESC, "_GCLEAR$"
e_fab_clear:
q_fab_scroll:	.dl e_fab_scroll-q_fab_scroll-3
		.db ESC, "_GSCROLL0;-2$", ESC, "_GSCROLL3;0$"
e_fab_scroll:
q_thick:	.dl e_thick-q_thick-3
		.db ESC, "_GPENW4$"
e_thick:
q_thin:		.dl e_thin-q_thin-3
		.db ESC, "_GPENW1$"
e_thin:

q_font:		.dl e_font-q_font-3
		.db ESC, "_#F64201$", "New font"
e_font:
; Back to FabGL's font for 80 columns.
q_font_80:	.dl e_font_80-q_font_80-3
		.db ESC, "[?40h", ESC, "[?3l"
e_font_80:
q_deccolm_on:	.dl e_deccolm_on-q_deccolm_on-3
		.db ESC, "[?40h"
e_deccolm_on:
q_deccolm:	.dl e_deccolm-q_deccolm-3
		.db ESC, "[?3hWide", ESC, "[?3lNarrow"
e_deccolm:

; Eight sprites: 16x16 masks, 8x8 RGBA2222 and 4x4 RGBA8888.
	macro mask_sprite SPR_NUM, SPR_RGB
	.db ESC, "_GSPRITEDEF", SPR_NUM, ";16;16;M;", SPR_RGB, ";"
	.db "07E01FF83FFC7FFE7E7EFC3FF81FF00F"
	.db "F00FF81FFC3F7E7E7FFE3FFC1FF807E0$"
	endmacro

	macro rgba2222_sprite SPR_NUM
	.db ESC, "_GSPRITEDEF", SPR_NUM, ";8;8;2;"
	.db "0000C3C3C3C3000000C3F3F3F3F3C300C3F3FFFFFFFFF3C3C3F3FFFFFFFFF3C3"
	.db "C3F3FFFFFFFFF3C3C3F3FFFFFFFFF3C300C3F3F3F3F3C3000000C3C3C3C30000$"
	endmacro

	macro rgba8888_sprite SPR_NUM
	.db ESC, "_GSPRITEDEF", SPR_NUM, ";4;4;8;"
	.db "00000000FF0000FFFF0000FF00000000FF0000FFFFFF00FFFFFF00FFFF0000FF"
	.db "FF0000FFFFFF00FFFFFF00FFFF0000FF00000000FF0000FFFF0000FF00000000$"
	endmacro

q_sprites_make:	.dl e_sprites_make-q_sprites_make-3
		.db ESC, "_GSPRITECOUNT8$"
		mask_sprite "0", "255;255;0"
		mask_sprite "1", "0;255;255"
		mask_sprite "2", "255;0;255"
		mask_sprite "3", "0;255;0"
		rgba2222_sprite "4"
		rgba2222_sprite "5"
		rgba8888_sprite "6"
		rgba8888_sprite "7"
e_sprites_make:
q_sprites_free:	.dl e_sprites_free-q_sprites_free-3
		.db ESC, "_GSPRITECOUNT0$"
e_sprites_free:

fname:		.asciz "termbench_results.txt"

msg_start:	.db "termbench: 47 tests in 4 modes, about 7 minutes.", 13, 10
		.asciz "Press ESC to abort (checked between tests).", 13, 10
msg_abort:	.asciz "termbench: aborted, no results written.", 13, 10
msg_saved:	.asciz 13, 10, "Results written to termbench_results.txt", 13, 10
msg_save_failed: .asciz 13, 10, "Could not write termbench_results.txt", 13, 10
msg_failed:	.asciz "termbench: the terminal stopped answering in test: "
msg_crlf:	.asciz 13, 10

txt_header:
	.db 10, "Agon VDP terminal mode benchmark (termbench)", 10, 10
	.db "Each test repeats one operation for 120 ticks of sysvar_time", 10
	.db "(60 vsyncs, 2 seconds at 60Hz). Figures are operations per second;", 10
	.db "scores are geometric means.", 10
	.db "* agon-vdp does not have these, and takes them as other attributes.", 10, 10
	.db "                                  Mode 6      Mode 5      Mode 4      Mode 3", 10
	.db "                               2 colours   4 colours  16 colours  64 colours", 10
txt_rule:
	.asciz "----------------------------------------------------------------------------", 10
txt_mode_score:	.asciz "Mode score"
txt_overall:	.asciz 10, "Overall score (all modes): "

	include "vdpbench_tables.inc"

; ---------------------------------------------------------------------------
; Variables

sysvars:	.dl 0
orig_mode:	.db 0
cur_mode:	.db 0
mode_idx:	.db 0
test_idx:	.db 0
failed:		.db 0			; the terminal did not answer
type_n:		.db 0
sync_n:		.db 0
sync_t:		.dl 0
term_n:		.db 0
sync_col:	.db 0
poll_n:		.db 0
poll_byte:	.db 0
mos_vector:	.dl 0
; The interrupt handler's (these three in this order: see expect).
want_byte:	.db 0
want_prev:	.db 0
got:		.db 0
rx_prev:	.db 0
esc_count:	.db 0
seed:		.dl 0
count:		.dl 0
t_start:	.dl 0
elapsed:	.dl 0
name_ptr:	.dl 0
setup_ptr:	.dl 0
iter_ptr:	.dl 0
teardown_ptr:	.dl 0
m_lo:		.dl 0
m_hi:		.db 0
divisor:	.dl 0
div_count:	.db 0
e_int:		.db 0
log_sum:	.dl 0
log_total:	.dl 0
fmt_width:	.dl 0
fmt_p:		.dl 0
out_end:	.dl 0
numbuf:		.blkb 16, 0
numbuf_end:
results:	.blkb NTESTS*NMODES*4, 0
mode_scores:	.blkb NMODES*4, 0
overall_score:	.blkb 4, 0
opbuf:					; the operation, after the program;
outbuf:					; then the report
