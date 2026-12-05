(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Combinational frame checks. The caller owns beat order, accumulator resets,
   exact frame length, and the independent manifest and digest-done signals. *)
From Koika Require Import CircuitSemantics.
Import PrimTyped.

Inductive pin := Beat | Index | Kind | Length | Object | Version | Ordinal | Dataset
              | SeenHeaderError | SeenPaddingError | Received | ExpectedHash | ActualHash | HashDone.
Definition width p := match p with
  | Beat | ExpectedHash | ActualHash => 256 | Index => 7 | Kind => 16
  | Length | Received => 32 | Object | Dataset => 128 | Version | Ordinal => 64
  | _ => 1 end.
Definition no_external (e: Empty_set) : CExternalSignature := match e with end.
Definition wire := @circuit unit pin Empty_set (fun _ => unit) width no_external.
Definition input p : wire (width p) := CReadRegister p.
Definition literal n (x: N) : wire n := CConst (Bits.of_N n x).
Definition ne {n} (a b: wire n) : wire 1 := CBinop (EqBits n true) a b.
Definition eqw {n} (a b: wire n) : wire 1 := CBinop (EqBits n false) a b.
Definition catw {m n} (hi:wire m) (lo:wire n) : wire (n+m) := CBinop (Concat m n) hi lo.

(* Lane 0 is the first byte on media, in bits 7:0. Header constants and
   identity fields come from the independent command, not the observed beat. *)
Definition header0 : wire 256 := catw (input Object) (catw (input Length)
    (catw (input Kind) (catw (literal 16 1) (literal 64 0x004d524645444954)))).
Definition header1 : wire 256 := catw (input Dataset) (catw (input Ordinal) (input Version)).
Definition header_error : wire 1 := COr (input SeenHeaderError)
    (COr (CAnd (eqw (input Index) (literal 7 0)) (ne (input Beat) header0))
         (CAnd (eqw (input Index) (literal 7 1)) (ne (input Beat) header1))).

Definition bad_lane (i:nat) : wire 1 :=
  let pos := catw (literal 20 0) (catw (input Index) (literal 5 (N.of_nat i))) in
  let stop := CBinop (Plus 32) (literal 32 64) (input Length) in
  CAnd (CBinop (Compare false cGe 32) pos stop)
       (ne (CUnop (Slice 256 (8*i) 8) (input Beat)) (literal 8 0)).
Definition padding_error : wire 1 := fold_right (fun i acc => COr (bad_lane i) acc)
    (input SeenPaddingError) (seq 0 32).

(* Codes 0..5 follow the Rust verifier's precedence. 6 means the digest is
   not complete: no success. Even code 0 is not a storage receipt. *)
Definition decide (wrong_size too_long wrong_header bad_padding done matches:wire 1) : wire 3 :=
  CMux wrong_size (literal 3 1)
  (CMux too_long (literal 3 2)
  (CMux wrong_header (literal 3 3)
  (CMux bad_padding (literal 3 4)
  (CMux done (CMux matches (literal 3 0) (literal 3 5)) (literal 3 6))))).
Definition verdict : wire 3 := decide
  (ne (input Received) (literal 32 4096))
  (CBinop (Compare false cGt 32) (input Length) (literal 32 4032))
  (COr (input SeenHeaderError) (CAnd (ne (input Kind) (literal 16 1))
                                    (ne (input Kind) (literal 16 2))))
  (input SeenPaddingError) (input HashDone) (eqw (input ActualHash) (input ExpectedHash)).

Definition pins := ContextEnv.(env_t) (fun p => bits (width p)).
Definition eval {n} (r:pins) (c:wire n) :=
  interp_circuit r (fun e:Empty_set => match e with end) c.
Definition high r (c:wire 1) := Bits.single (eval r c).

(* No byte lane can disappear from the reduction, and an error on an earlier
   beat cannot be cleared by a clean beat. This is a property of the actual
   padding_error circuit, for every pin assignment, not just replay vectors. *)
Section Padding.
Lemma high_or r (a b:wire 1) : high r (COr a b) = orb (high r a) (high r b).
Proof. reflexivity. Qed.
Local Opaque high bad_lane.
Lemma lanes_clean_iff r lanes :
  high r (fold_right (fun i acc => COr (bad_lane i) acc) (input SeenPaddingError) lanes) = false <->
  high r (input SeenPaddingError) = false /\ (forall i, In i lanes -> high r (bad_lane i) = false).
Proof.
  induction lanes as [|i rest IH].
  - cbn [fold_right In]. split.
    + intros prev. split; [exact prev|]. intros i [].
    + intros [prev _]. exact prev.
  - cbn [fold_right In]. rewrite high_or, Bool.orb_false_iff, IH.
    split.
    + intros [head [prev tail]]. split; [exact prev|]. intros j [<-|inside]; auto.
    + intros [prev all]. split; [apply all; now left|]. split; [exact prev|].
      intros j inside. apply all. now right.
Qed.

Theorem padding_clean_iff r : high r padding_error = false <->
  high r (input SeenPaddingError) = false /\ (forall i, i < 32 -> high r (bad_lane i) = false).
Proof.
  unfold padding_error. rewrite lanes_clean_iff.
  split; intros [h H]; split; try assumption; intros i Hi; apply H.
  - apply in_seq. lia.
  - apply in_seq in Hi. lia.
Qed.
End Padding.

(* Independent of the hash producer. For every assignment to all pins, the
   terminal mux can emit zero iff all six predicates have these values. *)
Theorem decide_success_iff r a b c d ready eqdigest :
  eval r (decide a b c d ready eqdigest) = Bits.of_nat 3 0 <->
    high r a = false /\ high r b = false /\ high r c = false /\ high r d = false /\
    high r ready = true /\ high r eqdigest = true.
Proof.
  match goal with |- _ <-> ?rhs => change ((if high r a then Bits.of_nat 3 1 else if high r b then Bits.of_nat 3 2
    else if high r c then Bits.of_nat 3 3 else if high r d then Bits.of_nat 3 4
    else if high r ready then if high r eqdigest then Bits.of_nat 3 0 else Bits.of_nat 3 5
    else Bits.of_nat 3 6) = Bits.of_nat 3 0 <-> rhs) end.
  destruct (high r a), (high r b), (high r c), (high r d), (high r ready), (high r eqdigest);
    intuition discriminate.
Qed.
