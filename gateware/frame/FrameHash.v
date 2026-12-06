(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* One unkeyed BLAKE3-256 context for exactly 4096 bytes; no partial blocks,
   XOF, or externally supplied chaining values. All slices are static wires. *)
From Koika Require Import TypedSemantics Parsing Desugaring TypeInference.
Import PrimUntyped.

Inductive reg := Phase | Chunk | BlockNo | RoundNo | Node | LowBeat | CV
               | EarlierLeaf | LeftTree | Message | MixState.
Definition width r := match r with
  | Phase | RoundNo => 3 | Chunk | Node => 2 | BlockNo => 4
  | Message | MixState => 512 | _ => 256 end.
Definition R r := bits_t (width r).
Inductive port := Exchange.
Definition Sigma (_:port) : ExternalSignature := {$ bits_t 259 ~> bits_t 260 $}.
Notation expr := (uaction unit string string reg port).
Definition lit w (n:N) : expr := USugar (UConstBits (Bits.of_N w n)).
Definition cut off n (a:expr) : expr := UUnop (UBits1 (USlice off n)) a.
Definition word i := cut (32*i) 32.
Definition cat (hi lo:expr) : expr := UBinop (UBits2 UConcat) hi lo.
Definition pack_le (words:list expr) : expr :=
  match words with [] => lit 0 0 | w::ws => fold_left (fun lo hi => cat hi lo) ws w end.
Definition rotr k (a:expr) := cat (cut 0 k a) (cut k (32-k) a).
Definition iv := lit 256 0x5be0cd191f83d9ab9b05688c510e527fa54ff53a3c6ef372bb67ae856a09e667.
Definition init_mix cv counter flags :=
  pack_le [cv; cut 0 128 iv; counter; lit 32 0; lit 32 64; flags].

(* One G lane. Bind each intermediate once; rotations are wiring, not a
   variable shifter. Return the four new words in order a,b,c,d (low first). *)
Definition g (a b c d x y:expr) : expr := {{
  let aa := (`a` + `b`) + `x` in
  let dd := `rotr 16 {{ ` d ` ^ aa }}` in
  let cc := `c` + dd in
  let bb := `rotr 12 {{ `b` ^ cc }}` in
  let aaa := (aa + bb) + `y` in
  let ddd := `rotr 8 {{ dd ^ aaa }}` in
  let ccc := cc + ddd in
  let bbb := `rotr 7 {{ bb ^ ccc }}` in
  ddd ++ ccc ++ bbb ++ aaa }}.

(* Statically wire the four independent G lanes, then undo the diagonal
   indexing so the next layer sees the ordinary 4x4 word matrix again. *)
Definition layer (diagonal:bool) (s m:expr) : expr :=
  let shift row := if diagonal then row else 0 in
  let lane col := let at_row row := word (4*row + (col + shift row) mod 4) s in
    let i := (if diagonal then 8 else 0) + 2*col in
    g (at_row 0) (at_row 1) (at_row 2) (at_row 3) (word i m) (word (S i) m) in
  let name col := nth col ["lane0";"lane1";"lane2";"lane3"] "" in
  let result i := let row := i / 4 in
    word row (UVar (name ((i mod 4 + 4 - shift row) mod 4))) in
  fold_right (fun col body => UBind (name col) (lane col) body)
    (pack_le (map result (seq 0 16))) (seq 0 4).
Definition one_round (s m:expr) : expr :=
  UBind "columns" (layer false s m) (layer true (UVar "columns") m).
Definition permute (m:expr) := pack_le (map (fun i => word i m)
  [2;6;3;10;7;0;4;13;1;11;12;5;9;14;15;8]).

(* Phase 0 idle, 1/2 ready for low/high beat, 3 compress, 4 holding digest.
   Node 0 leaf block, 1 parent of two chunks, 2 final root. *)
Definition more_input : expr := {{ write0(Phase, |3`d1|) }}.
Definition start_parent (left right:expr) (root:bool) : expr := {{
  write0(Message, `right` ++ `left`);
  write0(MixState, `init_mix iv (lit 32 0) (lit 32 (if root then 12 else 4))`);
  write0(Node, `lit 2 (if root then 2 else 1)`);
  write0(RoundNo, |3`d0|) }}.
Definition finish (out:expr) : expr := {{
  if read0(Node) == |2`d2| then
    (write0(CV, `out`); write0(Phase, |3`d4|))
  else if read0(Node) == |2`d1| then
    (if read0(Chunk) == |2`d3| then `start_parent {{read0(LeftTree)}} out true`
     else (write0(LeftTree, `out`); write0(Chunk, |2`d2|); `more_input`))
  else if read0(BlockNo) != |4`d15| then
    (write0(CV, `out`); write0(BlockNo, read0(BlockNo) + |4`d1|); `more_input`)
  else (write0(BlockNo, |4`d0|);
    if `cut 0 1 {{read0(Chunk)}}` then `start_parent {{read0(EarlierLeaf)}} out false`
    else (write0(EarlierLeaf, `out`); write0(Chunk, read0(Chunk) + |2`d1|); `more_input`)) }}.
Definition mix : expr := {{
  let m := read0(Message) in
  let s := `one_round {{read0(MixState)}} {{m}}` in
  if read0(RoundNo) == |3`d6| then
    let cv := (`cut 0 256 {{s}}` ^ `cut 256 256 {{s}}`) in `finish {{cv}}`
  else (write0(MixState, s); write0(Message, `permute {{m}}`);
        write0(RoundNo, read0(RoundNo) + |3`d1|)) }}.
Definition load_high (beat:expr) : expr := {{
  let firstBlock := read0(BlockNo) == |4`d0| in
  let lastBlock := read0(BlockNo) == |4`d15| in
  let cv := if firstBlock then `iv` else read0(CV) in
  let flags := zeroExtend((lastBlock ++ firstBlock), 32) in
  write0(MixState, `init_mix {{cv}} {{zeroExtend(read0(Chunk), 32)}} {{flags}}`);
  write0(Message, `beat` ++ read0(LowBeat)); write0(RoundNo, |3`d0|);
  write0(Node, |2`d0|); write0(Phase, |3`d3|) }}.
(* The standalone port and integrated verifier run this same state update. *)
Definition advance : expr := {{
  if `cut 259 1 {{bus}}` then write0(Phase, |3`d0|)
  else match read0(Phase) with
  | |3`d0| => when `cut 258 1 {{bus}}` do
      (write0(Chunk, |2`d0|); write0(BlockNo, |4`d0|); `more_input`)
  | |3`d1| => when `cut 257 1 {{bus}}` do
      (write0(LowBeat, `cut 0 256 {{bus}}`); write0(Phase, |3`d2|))
  | |3`d2| => when `cut 257 1 {{bus}}` do `load_high (cut 0 256 {{bus}})`
  | |3`d3| => `mix`
  | |3`d4| => when `cut 256 1 {{bus}}` do write0(Phase, |3`d0|)
  return default: write0(Phase, |3`d0|)
  end }}.
(* One shared expression for the sampled port and the cycle-differential observer. *)
Definition with_offer (k:expr -> expr) : expr := {{
  let startReady := read0(Phase) == |3`d0| in
  let beatReady := (read0(Phase) == |3`d1|) || (read0(Phase) == |3`d2|) in
  let resultValid := read0(Phase) == |3`d4| in
  let payload := if resultValid then read0(CV) else |256`d0| in
  `k {{ startReady ++ beatReady ++ resultValid ++ payload }}` }}.
Definition offer_body := with_offer (fun word => word).
Definition tick_body : expr := with_offer (fun word => {{
  let bus := extcall Exchange(`word`) in `advance` }}).
Definition checked := tc_rule R Sigma tt (desugar_action tt tick_body).
Definition tick := extract_success checked (eq_refl true <: is_success checked = true).
Inductive rule_id := Tick.
Definition schedule : scheduler unit rule_id := Tick |> done.
Definition rules (_:rule_id) := tick.
Definition initial r : R r := Bits.zero.
