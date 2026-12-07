; vdpbench - Agon VDP text and graphics benchmark
;
; Runs every test in each of the 320x240 modes 11, 10, 9 and 8 (2, 4, 16 and
; 64 colours), one mode at a time so the monitor only re-syncs four times.
; Each test repeats one VDU operation (with pseudo-random coordinates and
; colours, the same sequence on every VDP) for TEST_TICKS ticks of
; sysvar_time, which MOS advances by 2 every vsync: 60 frames, 2 seconds at
; 60Hz. Before the clock is read, a general poll round trip makes sure the
; VDP has finished everything sent, so the figures are operations the VDP
; actually completed per second.
;
; Scores are geometric means of the per-test rates: one per mode, and one
; over all tests in all modes. Results go to vdpbench_results.txt and to the
; screen. ESC (checked between tests) aborts.
;
; Assemble with ez80asm: ez80asm vdpbench.asm vdpbench.bin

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

sv_time:	equ $00			; 4: +2 every vsync
sv_keyascii:	equ $05
sv_scrColours:	equ $15
sv_vkeycount:	equ $19
sv_scrMode:	equ $27
sv_gp:		equ $37

TEST_TICKS:	equ 120			; 60 vsyncs: 2s at 60Hz
SYNC_TIMEOUT:	equ 1200		; give up on a lost general poll after 10s
BITMAP_ID:	equ 200			; buffer 64000+200
BITMAP_BUF:	equ 64000+BITMAP_ID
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
	ld a,(ix+sv_vkeycount)
	ld (keycount),a

	ld hl,msg_start
	call print_z
	call upload_bitmap
	call upload_tiles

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
	call print_report
	call save_report
	jr @exit

@aborted:
	call restore_screen
	ld hl,msg_abort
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

; Run every test in mode mode_list[mode_idx]. Carry set if ESC aborted.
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
	ld hl,seq_mode_init
	ld bc,seq_mode_init_len
	rst.lil $18
	call vdp_sync			; the mode's sysvars are in by the reply
	ld ix,(sysvars)
	ld a,(ix+sv_scrColours)
	dec a
	ld (mask),a

	xor a
	ld (test_idx),a
@test_loop:
	call check_escape
	ret c
	call run_test
	ld a,(test_idx)
	inc a
	ld (test_idx),a
	cp NTESTS
	jr nz,@test_loop
	or a
	ret

; Run test test_idx in the current mode and store its rate in tenths of an
; operation per second.
run_test:
	ld a,(test_idx)
	call test_entry			; HL = table entry
	inc hl				; skip the name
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
	call call_hl

	call vdp_sync
	ld ix,(sysvars)
	ld hl,(ix+sv_time)
	ld (t_start),hl
	ld hl,0
	ld (count),hl

@loop:
	ld a,(auto_colour)
	or a
	jr z,@same_colour
	ld a,(count)
	and 15
	call z,rand_colour		; a new colour every 16 operations
@same_colour:
	ld hl,(iter_ptr)
	call call_hl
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

	call vdp_sync			; wait for the VDP to catch up
	ld ix,(sysvars)
	ld hl,(ix+sv_time)
	ld de,(t_start)
	or a
	sbc hl,de
	ld (elapsed),hl

	ld hl,(teardown_ptr)
	call call_hl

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

; Common state before each test: VDU 4, default viewports, black
; backgrounds, a cleared screen, the brightest foreground in GCOL mode 0, and
; the graphics cursor in the middle of the screen.
prepare:
	ld hl,seq_prep
	ld bc,seq_prep_len
	rst.lil $18
	ld a,17
	rst.lil $10
	ld a,(mask)
	rst.lil $10
	ld a,18
	rst.lil $10
	xor a
	rst.lil $10
	ld a,(mask)
	rst.lil $10
	xor a
	ld (gmode),a
	inc a
	ld (auto_colour),a
	ld hl,SEED
	ld (seed),hl
	ret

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

; Carry set if ESC was pressed since the last call.
check_escape:
	ld ix,(sysvars)
	ld a,(ix+sv_vkeycount)
	ld hl,keycount
	cp (hl)
	jr z,@no
	ld (hl),a
	ld a,(ix+sv_keyascii)
	cp 27
	jr nz,@no
	scf
	ret
@no:
	or a
	ret

; Back to the mode we started in, with the cursor and logical coordinates
; on, and our bitmap gone.
restore_screen:
	ld a,22
	rst.lil $10
	ld a,(orig_mode)
	rst.lil $10
	ld hl,seq_restore
	ld bc,seq_restore_len
	rst.lil $18
	jp vdp_sync

; Bitmap BITMAP_ID: 16x16 RGBA8888, a colour gradient.
upload_bitmap:
	ld hl,seq_bitmap
	ld bc,seq_bitmap_len
	rst.lil $18
	ld d,0				; y
@y:
	ld e,0				; x
@x:
	ld a,e
	add a,a
	add a,a
	add a,a
	add a,a
	rst.lil $10			; red
	ld a,d
	add a,a
	add a,a
	add a,a
	add a,a
	rst.lil $10			; green
	ld a,e
	xor d
	add a,a
	add a,a
	add a,a
	add a,a
	rst.lil $10			; blue
	ld a,255
	rst.lil $10			; alpha
	inc e
	ld a,e
	cp 16
	jr nz,@x
	inc d
	ld a,d
	cp 16
	jr nz,@y
	ret

; The tile engine (VDU 23,0,&C2, enabled by VDP variable &0300): bank 0
; with tiles 1-4 (gradients with transparent pixels), a 32x32 map of tiles
; 0-4 in every flip, and a 40x30 layer. Kept through mode changes.
upload_tiles:
	ld hl,seq_tiles_on
	ld bc,seq_tiles_on_len
	rst.lil $18
	ld a,1
	ld (tile_n),a
@tile:
	ld hl,seq_tile_load
	ld bc,5
	rst.lil $18
	ld a,(tile_n)
	rst.lil $10
	ld e,0				; pixel n
@px:
	ld a,e
	and $12
	cp $12
	ld a,0
	jr z,@send			; transparent
	push de
	ld a,(tile_n)
	ld d,a
	mlt de
	ld a,e				; n * tile
	pop de
	ld hl,tile_n
	add a,(hl)
	and $3F
	or $C0
@send:
	rst.lil $10
	inc e
	ld a,e
	cp 64
	jr nz,@px
	ld a,(tile_n)
	inc a
	ld (tile_n),a
	cp 5
	jr nz,@tile

	ld hl,seq_map_init
	ld bc,seq_map_init_len
	rst.lil $18
	ld d,0				; y
@my:
	ld e,0				; x
@mx:
	push de
	ld hl,seq_map_set
	ld bc,5
	rst.lil $18
	pop de
	ld a,e
	rst.lil $10
	ld a,d
	rst.lil $10
	ld a,e				; tile (3x + y) mod 5
	add a,a
	add a,e
	add a,d
@mod:
	sub 5
	jr nc,@mod
	add a,5
	rst.lil $10
	ld a,e				; flip
	xor d
	and 3
	rst.lil $10
	inc e
	ld a,e
	cp 32
	jr nz,@mx
	inc d
	ld a,d
	cp 32
	jr nz,@my

	ld hl,seq_layer_init
	ld bc,seq_layer_init_len
	rst.lil $18
	ret

; ---------------------------------------------------------------------------
; Pseudo-random numbers and VDU helpers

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

; A = random colour index other than 0. Clobbers HL.
rand_col:
	call rand16
	ld a,(mask)
	and l
	ret nz
	ld a,(mask)
	ret

; New random text and graphics foreground colours (graphics in gmode).
rand_colour:
	call rand_col
	ld (colour),a
	ld a,17
	rst.lil $10
	ld a,(colour)
	rst.lil $10
	ld a,18
	rst.lil $10
	ld a,(gmode)
	rst.lil $10
	ld a,(colour)
	rst.lil $10
	ret

; VDU 25, A, HL; DE;
plot:
	push af
	ld a,25
	rst.lil $10
	pop af
	rst.lil $10
	ld a,l
	rst.lil $10
	ld a,h
	rst.lil $10
	ld a,e
	rst.lil $10
	ld a,d
	rst.lil $10
	ret

; PLOT A at a random point.
plot_rand:
	push af
	call rand_xy
	pop af
	jp plot

; MOVE HL, DE
move:
	ld a,4
	jp plot

; ---------------------------------------------------------------------------
; Tests: setup, one operation, teardown

nothing:
	ret

; 16 characters at a random text position (VDU 31).
it_text:
	ld a,31
	rst.lil $10
	call rand16
	ld a,l
	and 15
	rst.lil $10
@row:
	call rand16
	ld a,l
	and 31
	cp 30
	jr nc,@row
	rst.lil $10
	ld hl,str_chars
	ld bc,16
	rst.lil $18
	ret

; CR, LF on the bottom line (scrolling the screen), then 32 characters.
setup_scroll_text:
	ld hl,seq_bottom
	ld bc,3
	rst.lil $18
	ret
it_scroll_text:
	ld hl,str_crlf_line
	ld bc,34
	rst.lil $18
	ret

; 8 characters at a random graphics position (VDU 5).
setup_gtext:
	ld a,5
	rst.lil $10
	ret
it_gtext:
	call rand_xy
	call move
	ld hl,str_chars
	ld bc,8
	rst.lil $18
	ret
teardown_gtext:
	ld a,4
	rst.lil $10
	ret

; CLS in a random text background colour.
it_cls:
	call rand_col
	or 128
	ld c,a
	ld a,17
	rst.lil $10
	ld a,c
	rst.lil $10
	ld a,12
	rst.lil $10
	ret

; CLG in a random graphics background colour.
it_clg:
	call rand_col
	or 128
	ld c,a
	ld a,18
	rst.lil $10
	xor a
	rst.lil $10
	ld a,c
	rst.lil $10
	ld a,16
	rst.lil $10
	ret

; Something on screen to scroll or copy: 32 random triangles.
setup_content:
	ld b,32
@l:
	push bc
	call rand_colour
	call it_tri
	pop bc
	djnz @l
	ret

; Scroll the whole screen up 1 pixel (VDU 23,7).
it_vscroll:
	ld hl,seq_scroll
	ld bc,5
	rst.lil $18
	ret

it_pixel:
	ld a,69
	jp plot_rand

it_line:
	ld a,5
	jp plot_rand

setup_dotted:
	ld hl,seq_dotted
	ld bc,seq_dotted_len
	rst.lil $18
	ret
it_dotted:
	ld a,21
	jp plot_rand
teardown_dotted:
	ld hl,seq_undotted
	ld bc,4
	rst.lil $18
	ret

setup_thick:
	ld hl,seq_thick
	ld bc,3
	rst.lil $18
	ret
teardown_thick:
	ld hl,seq_thin
	ld bc,3
	rst.lil $18
	ret

it_tri:
	ld a,85
	jp plot_rand

it_rect:
	ld a,101
	jp plot_rand

setup_xor:
	ld a,3
	ld (gmode),a
	ret

it_para:
	ld a,117
	jp plot_rand

; Move to a random centre, then a relative PLOT of radius;0.
it_circle:
	ld a,$91
	jr circle_common
it_fcircle:
	ld a,$99
circle_common:
	ld (plotc),a
	call rand_xy
	call move
	call rand_r
	ld hl,0
	ld l,a
	ld de,0
	ld a,(plotc)
	jp plot

; Start (centre + r, centre y), centre, then a random end point.
it_arc:
	ld a,$A5
	jr arc_common
it_segment:
	ld a,$AD
	jr arc_common
it_sector:
	ld a,$B5
arc_common:
	ld (plotc),a
	call rand_xy
	ld (cx),hl
	ld (cy),de
	call rand_r
	ld de,0
	ld e,a
	ld hl,(cx)
	add hl,de
	ld de,(cy)
	call move
	ld hl,(cx)
	ld de,(cy)
	call move
	ld a,(plotc)
	jp plot_rand

; Centre, the rightmost point, then the top point.
it_ellipse:
	ld a,$C5
	jr ellipse_common
it_fellipse:
	ld a,$CD
ellipse_common:
	ld (plotc),a
	call rand_xy
	ld (cx),hl
	ld (cy),de
	call move
	call rand_r
	ld de,0
	ld e,a
	ld hl,(cx)
	add hl,de
	ld de,(cy)
	call move
	call rand_r
	ld de,0
	ld e,a
	ld hl,(cy)
	add hl,de
	ex de,hl
	ld hl,(cx)
	ld a,(plotc)
	jp plot

; A random rectangle up to 64x64, copied or moved to a random point.
it_copy:
	ld a,$BE
	jr copy_common
it_rmove:
	ld a,$BD
copy_common:
	ld (plotc),a
	call rand_xy
	ld (cx),hl
	ld (cy),de
	call move
	call rand_r
	ld de,0
	ld e,a
	ld hl,(cx)
	add hl,de
	push hl
	call rand_r
	ld de,0
	ld e,a
	ld hl,(cy)
	add hl,de
	ex de,hl
	pop hl
	call move
	ld a,(plotc)
	jp plot_rand

setup_bitmap:
	ld hl,seq_select_bitmap
	ld bc,4
	rst.lil $18
	ret
it_bitmap:
	ld a,$ED
	jp plot_rand

; A 5-point filled path: a move, then four path points. The next
; iteration's move closes and fills it.
it_path:
	call rand_xy
	call move
	ld b,4
@l:
	push bc
	ld a,$DD
	call plot_rand
	pop bc
	djnz @l
	ret

; Line and flood fills swap the foreground and background colours (0 and
; the brightest) between operations, so each always fills: line fill sweeps
; the rows, refilling each whole row; flood fill refills the whole screen.
setup_fill:
	xor a
	ld (auto_colour),a
	inc a
	ld (phase),a
	ld a,239
	ld (row),a
	ret

it_linefill:
	ld a,(row)
	inc a
	cp 240
	jr c,@same
	ld a,(phase)
	xor 1
	ld (phase),a
	xor a
@same:
	ld (row),a
	call fill_colours
	call rand_x
	ld de,0
	ld a,(row)
	ld e,a
	ld a,77
	jp plot

it_flood:
	ld a,(phase)
	xor 1
	ld (phase),a
	call fill_colours
	ld a,133
	jp plot_rand

; Phase 0: foreground brightest, background 0; phase 1 the other way round.
fill_colours:
	ld a,(phase)
	or a
	ld a,(mask)
	ld c,0
	jr z,@set
	ld c,a
	xor a
@set:					; A = foreground, C = background
	push af
	ld a,18
	rst.lil $10
	xor a
	rst.lil $10
	pop af
	rst.lil $10
	ld a,18
	rst.lil $10
	xor a
	rst.lil $10
	ld a,c
	or 128
	rst.lil $10
	ret

; Eight sprites of the bitmap; each operation moves one and updates.
setup_sprites:
	xor a
	ld (sprite_n),a
@l:
	ld hl,seq_sprite_sel
	ld bc,3
	rst.lil $18
	ld a,(sprite_n)
	rst.lil $10
	ld hl,seq_sprite_def
	ld bc,seq_sprite_def_len
	rst.lil $18
	ld a,(sprite_n)
	inc a
	ld (sprite_n),a
	cp 8
	jr nz,@l
	ld hl,seq_sprites_on
	ld bc,seq_sprites_on_len
	rst.lil $18
	ret
it_sprites:
	ld hl,seq_sprite_sel
	ld bc,3
	rst.lil $18
	call rand16
	ld a,l
	and 7
	rst.lil $10
	ld hl,seq_sprite_move
	ld bc,3
	rst.lil $18
	call rand_xy
	ld a,l
	rst.lil $10
	ld a,h
	rst.lil $10
	ld a,e
	rst.lil $10
	ld a,d
	rst.lil $10
	ld hl,seq_sprite_update
	ld bc,3
	rst.lil $18
	ret
teardown_sprites:
	ld hl,seq_sprites_reset
	ld bc,3
	rst.lil $18
	ret

; Tile tests keep the colours they were given.
setup_tiles:
	xor a
	ld (auto_colour),a
	ret

; Scroll the layer to a random map tile and pixel offset, then render and
; draw it: the whole screen.
it_tilelayer:
	ld hl,seq_layer_scroll
	ld bc,5
	rst.lil $18
	call rand16
	ld a,l
	and 31
	rst.lil $10			; map x
	ld a,h
	and 31
	rst.lil $10			; map y
	call rand16
	ld a,l
	and 7
	rst.lil $10			; x offset
	ld a,h
	and 7
	rst.lil $10			; y offset
	ld hl,seq_layer_draw
	ld bc,5
	rst.lil $18
	ret

; One tile from bank 0 at a random tile position, offset and flip.
it_tile:
	ld hl,seq_tile_draw
	ld bc,5
	rst.lil $18
	call rand16
	ld a,l
	and 3
	inc a
	rst.lil $10			; tile 1-4
	xor a
	rst.lil $10			; palette
	call rand_x
	srl h
	rr l
	srl h
	rr l
	srl h
	rr l
	ld a,l
	rst.lil $10			; x, 0-39 tiles
	call rand_y
	srl l
	srl l
	srl l
	ld a,l
	rst.lil $10			; y, 0-29 tiles
	call rand16
	ld a,l
	and 7
	rst.lil $10			; x offset
	ld a,l
	rrca
	rrca
	rrca
	and 7
	rst.lil $10			; y offset
	ld a,h
	and 3
	rst.lil $10			; flip
	ret

; ---------------------------------------------------------------------------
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

; Print the zero-terminated string at HL.
print_z:
	ld bc,0
	xor a
	rst.lil $18
	ret

; ---------------------------------------------------------------------------
; Data

mode_list:	.db 11, 10, 9, 8

; name, setup, operation, teardown
tests:
	.dl n_text, nothing, it_text, nothing
	.dl n_scroll_text, setup_scroll_text, it_scroll_text, nothing
	.dl n_gtext, setup_gtext, it_gtext, teardown_gtext
	.dl n_cls, nothing, it_cls, nothing
	.dl n_clg, nothing, it_clg, nothing
	.dl n_vscroll, setup_content, it_vscroll, nothing
	.dl n_pixel, nothing, it_pixel, nothing
	.dl n_line, nothing, it_line, nothing
	.dl n_dotted, setup_dotted, it_dotted, teardown_dotted
	.dl n_thick, setup_thick, it_line, teardown_thick
	.dl n_tri, nothing, it_tri, nothing
	.dl n_rect, nothing, it_rect, nothing
	.dl n_rect_xor, setup_xor, it_rect, nothing
	.dl n_para, nothing, it_para, nothing
	.dl n_circle, nothing, it_circle, nothing
	.dl n_fcircle, nothing, it_fcircle, nothing
	.dl n_arc, nothing, it_arc, nothing
	.dl n_segment, nothing, it_segment, nothing
	.dl n_sector, nothing, it_sector, nothing
	.dl n_ellipse, nothing, it_ellipse, nothing
	.dl n_fellipse, nothing, it_fellipse, nothing
	.dl n_copy, setup_content, it_copy, nothing
	.dl n_rmove, setup_content, it_rmove, nothing
	.dl n_bitmap, setup_bitmap, it_bitmap, nothing
	.dl n_path, nothing, it_path, nothing
	.dl n_linefill, setup_fill, it_linefill, nothing
	.dl n_flood, setup_fill, it_flood, nothing
	.dl n_sprites, setup_sprites, it_sprites, teardown_sprites
	.dl n_tilelayer, setup_tiles, it_tilelayer, nothing
	.dl n_tile, setup_tiles, it_tile, nothing
tests_end:
NTESTS:		equ 30			; entries in tests (checked: tests_end-tests = 30*12)

n_text:		.asciz "Text: 16 chars at VDU 31"
n_scroll_text:	.asciz "Text: scroll + 32 chars"
n_gtext:	.asciz "Text: 8 chars VDU 5"
n_cls:		.asciz "CLS"
n_clg:		.asciz "CLG"
n_vscroll:	.asciz "Scroll screen 1px"
n_pixel:	.asciz "Pixels"
n_line:		.asciz "Lines"
n_dotted:	.asciz "Dotted lines"
n_thick:	.asciz "Lines 4px thick"
n_tri:		.asciz "Filled triangles"
n_rect:		.asciz "Filled rectangles"
n_rect_xor:	.asciz "Filled rectangles (EOR)"
n_para:		.asciz "Filled parallelograms"
n_circle:	.asciz "Circles r<=64"
n_fcircle:	.asciz "Filled circles r<=64"
n_arc:		.asciz "Arcs r<=64"
n_segment:	.asciz "Segments r<=64"
n_sector:	.asciz "Sectors r<=64"
n_ellipse:	.asciz "Ellipses <=64"
n_fellipse:	.asciz "Filled ellipses <=64"
n_copy:		.asciz "Rect copy <=64x64"
n_rmove:	.asciz "Rect move <=64x64"
n_bitmap:	.asciz "Bitmap plot 16x16"
n_path:		.asciz "Fill path, 5 points"
n_linefill:	.asciz "Line fill 320px"
n_flood:	.asciz "Flood fill whole screen"
n_sprites:	.asciz "Sprite move + update"
n_tilelayer:	.asciz "Tile layer scroll + draw"
n_tile:		.asciz "Tile draw 8x8"

; Logical coordinates off, cursor off.
seq_mode_init:	.db 23, 0, $C0, 0, 23, 1, 0
seq_mode_init_len: equ $-seq_mode_init

; VDU 4, reset viewports, black text and graphics backgrounds, default line
; pattern and thickness, CLS, CLG, and the graphics cursor in the middle.
seq_prep:	.db 4, 26, 17, 128, 18, 0, 128, 23, 0, $F2, 0, 23, 23, 1, 12, 16
		.db 25, 4, 160, 0, 120, 0, 25, 4, 160, 0, 120, 0
seq_prep_len:	equ $-seq_prep

seq_restore:	.db 23, 0, $C0, 1, 23, 1, 1
		.db 23, 0, $A0, BITMAP_BUF & $FF, BITMAP_BUF >> 8, 2	; clear buffer
		.db 23, 0, $C2, $1F, 0, 23, 0, $C2, $17, 0	; free layer, map
		.db 23, 0, $C2, 7, 0, 23, 0, $F9, 0, 3		; free bank, tiles off
seq_restore_len: equ $-seq_restore

seq_sync:	.db 23, 0, $80
seq_bottom:	.db 31, 0, 29
seq_scroll:	.db 23, 7, 1, 3, 1
seq_dotted:	.db 23, 6, $E4, $E4, $E4, $E4, $E4, $E4, $E4, $E4
seq_dotted_len:	equ $-seq_dotted
seq_undotted:	.db 23, 0, $F2, 0
seq_thick:	.db 23, 23, 4
seq_thin:	.db 23, 23, 1
seq_bitmap:	.db 23, 27, 0, BITMAP_ID, 23, 27, 1, 16, 0, 16, 0
seq_bitmap_len:	equ $-seq_bitmap
seq_select_bitmap: .db 23, 27, 0, BITMAP_ID
seq_sprite_sel:	.db 23, 27, 4
seq_sprite_def:	.db 23, 27, 5, 23, 27, 6, BITMAP_ID, 23, 27, 11
seq_sprite_def_len: equ $-seq_sprite_def
seq_sprites_on:	.db 23, 27, 7, 8, 23, 27, 15
seq_sprites_on_len: equ $-seq_sprites_on
seq_sprite_move: .db 23, 27, 13
seq_sprite_update: .db 23, 27, 15
seq_sprites_reset: .db 23, 27, 17
seq_tiles_on:	.db 23, 0, $F8, 0, 3, 1, 0, 23, 0, $C2, 0, 0, 0, 0, 0
seq_tiles_on_len: equ $-seq_tiles_on
seq_tile_load:	.db 23, 0, $C2, 1, 0
seq_map_init:	.db 23, 0, $C2, $10, 0, 0, 0, 0
seq_map_init_len: equ $-seq_map_init
seq_map_set:	.db 23, 0, $C2, $11, 0
seq_layer_init:	.db 23, 0, $C2, $18, 0, 2, 0, 0
seq_layer_init_len: equ $-seq_layer_init
seq_layer_scroll: .db 23, 0, $C2, $1A, 0
seq_layer_draw:	.db 23, 0, $C2, $1E, 0
seq_tile_draw:	.db 23, 0, $C2, 6, 0

str_chars:	.db "The quick brown fox jumps"
str_crlf_line:	.db 13, 10, "0123456789ABCDEFGHIJKLMNOPQRSTUV"

fname:		.asciz "vdpbench_results.txt"

msg_start:	.db "vdpbench: 30 tests in 4 modes, about 4 minutes.", 13, 10
		.asciz "Press ESC to abort (checked between tests).", 13, 10
msg_abort:	.asciz "vdpbench: aborted, no results written.", 13, 10
msg_saved:	.asciz 13, 10, "Results written to vdpbench_results.txt", 13, 10
msg_save_failed: .asciz 13, 10, "Could not write vdpbench_results.txt", 13, 10

txt_header:
	.db "Agon VDP benchmark (vdpbench)", 10, 10
	.db "Each test repeats one operation for 120 ticks of sysvar_time", 10
	.db "(60 vsyncs, 2 seconds at 60Hz). Figures are operations per second;", 10
	.db "scores are geometric means.", 10, 10
	.db "                                 Mode 11     Mode 10      Mode 9      Mode 8", 10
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
mask:		.db 0
colour:		.db 0
gmode:		.db 0
auto_colour:	.db 0
plotc:		.db 0
phase:		.db 0
row:		.db 0
sprite_n:	.db 0
tile_n:		.db 0
sync_n:		.db 0
keycount:	.db 0
seed:		.dl 0
cx:		.dl 0
cy:		.dl 0
count:		.dl 0
t_start:	.dl 0
elapsed:	.dl 0
sync_t:		.dl 0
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
outbuf:					; the report, after the program
