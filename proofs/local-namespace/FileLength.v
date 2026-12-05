(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Bool.Bool Lia.
Require Import SparseRow SparseRead SparseSeek.
Import ListNotations.

(* The tree has checked its count; every call to Chunk::decode sees the old
   SparseRow length rule, with an interior slot exactly when a suffix remains. *)
Definition interior (rest:list nat) := match rest with [] => false | _ => true end.
Fixpoint accepted_rows (page:nat) (ws:list nat) := match ws with [] => true | w::rest =>
  length_ok (N.of_nat page) (N.of_nat w) (interior rest) && accepted_rows page rest end.
Definition admitted page ws := ws <> [] /\ accepted_rows page ws = true.
Lemma interior_by_index (pre:list nat) w rest :
  (S (length pre) <? length (pre ++ w::rest)) = interior rest.
Proof. rewrite length_app; destruct rest; cbn [length interior]; match goal with |- (?x <? ?y) = _ => destruct (Nat.ltb_spec x y); auto; lia end. Qed.
Theorem full_prefix_shape page ws : admitted page ws ->
  exists k tail, ws = repeat page k ++ [tail] /\ 0 < tail <= page.
Proof.
  induction ws as [|w rest IH]; intros [Non A]; [contradiction|]. cbn [accepted_rows] in A.
  apply andb_true_iff in A as [Head Tail]. apply span_exact in Head as [Bound Full].
  destruct rest as [|v rest].
  - exists 0,w. cbn; split; [reflexivity|lia].
  - destruct (IH ltac:(split; [discriminate|exact Tail])) as [k [t [E T]]].
    specialize (Full eq_refl); assert (w=page) by lia. exists (S k),t; cbn; split; congruence.
Qed.
Definition compact_with {T} (mul add : T->T->T) (prefix page tail:T) := add (mul prefix page) tail.
Definition reported page (ws:list nat) := compact_with Nat.mul Nat.add (Nat.pred (length ws)) page (last ws 0).
Fixpoint logical (ws:list nat) := match ws with []=>0 | w::rest=>w + logical rest end.
Lemma canonical_size page k tail : let ws := repeat page k ++ [tail] in
  (length ws = S k /\ last ws 0 = tail /\ logical ws = k*page + tail).
Proof. cbv zeta. induction k as [|k IH]; [cbn; lia|]. destruct IH as [L [End Sum]].
  split; [cbn [repeat app length]; lia|]. split.
  - change (last (page :: (repeat page k ++ [tail])) 0 = tail).
    destruct (repeat page k ++ [tail]) eqn:E; [discriminate L|exact End].
  - cbn [repeat app logical Nat.mul]; lia.
Qed.
Theorem reported_exact page ws : admitted page ws -> reported page ws = logical ws.
Proof. intro A; destruct (full_prefix_shape _ _ A) as [k [t [-> T]]].
  destruct (canonical_size page k t) as [L [End Sum]]. unfold reported,compact_with; rewrite L,End,Sum; reflexivity. Qed.
Theorem reported_safe page slots wordmax ws : admitted page ws -> length ws <= slots -> slots*page <= wordmax ->
  0 < reported page ws <= wordmax /\ (Nat.pred (length ws))*page <= wordmax.
Proof. intros A Count Word; destruct (full_prefix_shape _ _ A) as [k [t [-> T]]].
  destruct (canonical_size page k t) as [L [End Sum]]. unfold reported,compact_with; rewrite L,End; cbn [Nat.pred]; rewrite L in Count; nia. Qed.
Lemma seek_end_sum rs base : SparseSeek.ending base rs = base + logical (map snd rs).
Proof. revert base; induction rs as [|[k w] cs IH]; intro b; cbn; [lia|rewrite IH; lia]. Qed.
Section Readers.
Context {Byte:Type} (zero:Byte).
Definition seek_run (c:@SparseRead.chunk Byte) := (match c with SparseRead.Hole _ => false | SparseRead.Frame _ _ => true end, SparseRead.width c).
Lemma stream_length (cs:list (@SparseRead.chunk Byte)) : length (flat_map (SparseRead.observed zero) cs) = logical (map SparseRead.width cs).
Proof. induction cs as [|c cs IH]; [reflexivity|]. cbn [flat_map map logical]; rewrite length_app, SparseRead.observed_width,IH; reflexivity. Qed.
Theorem common_eof page cs : admitted page (map SparseRead.width cs) ->
  let eof := reported page (map SparseRead.width cs) in
  eof = length (flat_map (SparseRead.observed zero) cs) /\ eof = SparseSeek.ending 0 (map seek_run cs).
Proof. intro A. cbv zeta. rewrite reported_exact by exact A. rewrite stream_length,seek_end_sum,map_map. split; reflexivity. Qed.
(* Direct frames, including empty files, use their verified payload length;
   unlike an indirect map, a direct frame need not contain even one byte. *)
Corollary direct_eof ok (payload:list Byte) : let cs := [SparseRead.Frame ok payload] in
  length payload = length (flat_map (SparseRead.observed zero) cs) /\
  length payload = SparseSeek.ending 0 (map seek_run cs).
Proof. cbv zeta; rewrite stream_length; cbn; lia. Qed.
End Readers.
