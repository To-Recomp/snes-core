//! Own (clean-room) 64-byte boot ROM, hand-assembled from the documented IPL
//! protocol: ports 0/1 = $AA/$BB ready signature, host writes $CC to port 0 to
//! start, block transfer with counter echo, jump to the uploaded address.
//!
//! Source (origin $FFC0; port N = $F4+N; $00/$01 = destination pointer):
//! ```text
//! FFC0  CD EF        MOV X,#$EF
//! FFC2  BD           MOV SP,X
//! FFC3  8F AA F4     MOV $F4,#$AA        ; ready signature
//! FFC6  8F BB F5     MOV $F5,#$BB
//! FFC9  E4 F4  wait: MOV A,$F4
//! FFCB  68 CC        CMP A,#$CC
//! FFCD  D0 FA        BNE wait
//! FFCF  BA F6  cmd:  MOVW YA,$F6         ; A=dest lo (port2), Y=dest hi (port3)
//! FFD1  DA 00        MOVW $00,YA
//! FFD3  BA F4        MOVW YA,$F4         ; A=port0, Y=port1 (command)
//! FFD5  C4 F4        MOV $F4,A           ; echo port0
//! FFD7  5D           MOV X,A             ; X = last echoed value
//! FFD8  DD           MOV A,Y
//! FFD9  F0 1F        BEQ run             ; port1 == 0 -> jump
//! FFDB  8D 00        MOV Y,#0            ; byte counter
//! FFDD  E4 F4  loop: MOV A,$F4           ; sample port0 exactly once
//! FFDF  C4 F8        MOV $F8,A           ; (aux RAM scratch)
//! FFE1  7E F8        CMP Y,$F8
//! FFE3  F0 06        BEQ store           ; port0 == counter -> data byte
//! FFE5  3E F8        CMP X,$F8
//! FFE7  F0 F4        BEQ loop            ; unchanged since our echo: keep waiting
//! FFE9  2F E4        BRA cmd             ; anything else: new command
//! FFEB  E4 F5  store:MOV A,$F5           ; port1 read only after port0 matched
//! FFED  D7 00        MOV [$00]+Y,A
//! FFEF  CB F4        MOV $F4,Y           ; echo counter
//! FFF1  DD           MOV A,Y
//! FFF2  5D           MOV X,A
//! FFF3  FC           INC Y
//! FFF4  D0 E7        BNE loop
//! FFF6  AB 01        INC $01             ; wrapped: next 256-byte page
//! FFF8  2F E3        BRA loop
//! FFFA  CD 00  run:  MOV X,#0
//! FFFC  1F 00 00     JMP [$0000+X]
//! FFFF  00           NOP padding
//! ```
pub const IPL: [u8; 64] = [
    0xCD, 0xEF, 0xBD, 0x8F, 0xAA, 0xF4, 0x8F, 0xBB, 0xF5, 0xE4, 0xF4, 0x68, 0xCC, 0xD0, 0xFA, 0xBA,
    0xF6, 0xDA, 0x00, 0xBA, 0xF4, 0xC4, 0xF4, 0x5D, 0xDD, 0xF0, 0x1F, 0x8D, 0x00, 0xE4, 0xF4, 0xC4,
    0xF8, 0x7E, 0xF8, 0xF0, 0x06, 0x3E, 0xF8, 0xF0, 0xF4, 0x2F, 0xE4, 0xE4, 0xF5, 0xD7, 0x00, 0xCB,
    0xF4, 0xDD, 0x5D, 0xFC, 0xD0, 0xE7, 0xAB, 0x01, 0x2F, 0xE3, 0xCD, 0x00, 0x1F, 0x00, 0x00, 0x00,
];
