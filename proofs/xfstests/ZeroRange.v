(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Import ListNotations.

(* Logical file contents, not physical allocation. Bytes outside eof are not
   readable. The operation models a successful positive-length fzero, no -k. *)
Record file := File { eof : nat; byte : nat -> nat }.
Definition read f i := if i <? eof f then Some (byte f i) else None.
Definition inside off len i := (off <=? i) && (i <? off + len).
Definition zero f off len := File (Nat.max (eof f) (off + len)) (fun i =>
  if inside off len i then 0 else if i <? eof f then byte f i else 0).
Lemma inside_spec off len i : inside off len i = true <-> off <= i < off+len.
Proof. unfold inside; rewrite andb_true_iff, Nat.leb_le, Nat.ltb_lt; tauto. Qed.
Theorem zero_inside f off len i : off <= i < off+len -> read (zero f off len) i = Some 0.
Proof.
  intro R. unfold read, zero; cbn [byte eof]. rewrite (proj2 (inside_spec _ _ _) R).
  destruct (Nat.ltb_spec i (Nat.max (eof f) (off+len))); [reflexivity|lia].
Qed.
Theorem zero_preserves f off len i : i < eof f -> (i < off \/ off+len <= i) ->
  read (zero f off len) i = Some (byte f i).
Proof.
  intros Before Outside. unfold read, zero; cbn [byte eof]. rewrite (proj2 (Nat.ltb_lt _ _) Before).
  destruct (Nat.ltb_spec i (Nat.max (eof f) (off+len))); [|lia].
  destruct (inside off len i) eqn:E; [apply inside_spec in E; lia|reflexivity].
Qed.
Theorem zero_gap f off len i : eof f <= i < off -> read (zero f off len) i = Some 0.
Proof.
  intro Gap. unfold read, zero, inside; cbn [byte eof]. rewrite (proj2 (Nat.leb_gt off i) ltac:(lia)),
    (proj2 (Nat.ltb_ge i (eof f)) ltac:(lia)).
  destruct (Nat.ltb_spec i (Nat.max (eof f) (off+len))); [reflexivity|lia].
Qed.
Theorem zero_eof f off len i : read (zero f off len) i = None <-> Nat.max (eof f) (off+len) <= i.
Proof. unfold read, zero; cbn [byte eof]. destruct (Nat.ltb_spec i (Nat.max (eof f) (off+len))); intuition (lia || discriminate). Qed.

Definition fixture b := File (2*b) (fun i => if i <? b then 65 else 66).
Definition ranges b := [(0,1);(0,b-1);(0,b);(0,b+1);(b-1,b);(b-1,b+1);
                         (b-1,b+2);(b,b);(b/2,b)].
Definition plan := flat_map (fun bits => let b := 2^bits in
  map (fun r => (b,r)) (ranges b)) [10;11;12;16].
Lemma row_count : length plan = 36.
Proof. reflexivity. Qed.
Lemma row_extent b off len : 2 <= b -> In (off,len) (ranges b) ->
  0 < len /\ off+len <= 2*b+1 /\
  (2*b < off+len <-> off = b-1 /\ len = b+2).
Proof.
  intros B R. assert (b/2 <= b) by (apply Nat.Div0.div_le_upper_bound; lia).
  cbn [ranges In] in R. repeat destruct R as [R|R]; try contradiction;
    injection R as <- <-; try fold (b/2); lia.
Qed.
Theorem crossing_case b : 0 < b -> let f := zero (fixture b) (b-1) (b+2) in
  eof f = 2*b+1 /\ read f (2*b) = Some 0.
Proof. intro Pos. split; [cbn; lia|apply zero_inside; lia]. Qed.

Fixpoint same_bytes n (a b : nat -> nat) := match n with 0 => true | S j =>
  if a j =? b j then same_bytes j a b else false end.
Lemma same_bytes_exact n a b : same_bytes n a b = true <-> forall i, i<n -> a i = b i.
Proof.
  induction n as [|j IH]; cbn; [intuition lia|]. destruct (Nat.eqb_spec (a j) (b j));
    [rewrite IH; split; intros H i I; destruct (Nat.eq_dec i j); subst; auto; apply H; lia|
     split; [discriminate|intro H; specialize (H j ltac:(lia)); congruence]].
Qed.
Definition matches expected size actual := (size =? eof expected) && same_bytes size (byte expected) actual.
Theorem matches_exact e n a : matches e n a = true <->
  n = eof e /\ forall i, i<n -> a i = byte e i.
Proof. unfold matches. rewrite andb_true_iff, Nat.eqb_eq, same_bytes_exact. firstorder congruence. Qed.

(* The private row path must still denote a regular file. Unobserved frames
   are a decoder error, not the same observation as a name returning ENOENT. *)
Inductive snapshot := Missing | Nonregular | Bytes (size : nat) (at_byte : nat -> nat).
Definition accepts expected rc s := match s with
  | Bytes n a => (rc =? 0) && matches expected n a | _ => false end.
Theorem accepts_exact expected rc s : accepts expected rc s = true <->
  rc = 0 /\ match s with Bytes n a => n = eof expected /\ forall i, i<n -> a i = byte expected i
                        | _ => False end.
Proof. destruct s; cbn [accepts]; try (split; [discriminate|tauto]);
  rewrite andb_true_iff, Nat.eqb_eq, matches_exact; tauto. Qed.

(* Counterfactual: zero the requested bytes but keep the old EOF. Model this
   separately so agreement on the upstream pread is a theorem, not an input. *)
Definition zero_keep f off len := File (eof f) (fun i =>
  if inside off len i then 0 else byte f i).

(* A refused operation may incorrectly zero the in-file part while leaving
   the length alone. Characterize exactly when a byte snapshot misses it. *)
Theorem refusal_misses_zero_iff f off len :
  matches f (eof f) (byte (zero_keep f off len)) = true <->
  forall i, i < eof f -> off <= i < off+len -> byte f i = 0.
Proof.
  rewrite matches_exact. cbn [zero_keep byte]. split.
  - intros [_ H] i E I. specialize (H i E).
    rewrite (proj2 (inside_spec _ _ _) I) in H. symmetry; exact H.
  - intro H. split; [reflexivity|]. intros i E.
    destruct (inside off len i) eqn:I; [|reflexivity].
    symmetry. apply H; [exact E|now apply inside_spec].
Qed.

Corollary crossing_refusal_detects_zero b : 0 < b ->
  matches (fixture b) (2*b) (byte (zero_keep (fixture b) b (2*b))) = false.
Proof.
  intro B. apply not_true_iff_false. intro H.
  pose proof ((proj1 (refusal_misses_zero_iff (fixture b) b (2*b))) H b) as Bad.
  cbn [fixture eof byte] in Bad. rewrite Nat.ltb_irrefl in Bad. lia.
Qed.

Lemma zero_keep_prefix f off len i : i < eof f ->
  read (zero_keep f off len) i = read (zero f off len) i.
Proof.
  intro H. unfold read, zero_keep, zero; cbn [byte eof].
  assert (i < Nat.max (eof f) (off + len)) as J by lia.
  rewrite (proj2 (Nat.ltb_lt _ _) H), (proj2 (Nat.ltb_lt _ _) J). reflexivity.
Qed.

Theorem accepts_keep_size_iff f off len :
  let k := zero_keep f off len in
  accepts (zero f off len) 0 (Bytes (eof k) (byte k)) = true <-> off+len <= eof f.
Proof.
  cbv zeta. rewrite accepts_exact. cbn [zero_keep zero byte eof]. split.
  - intros [_ [H _]]. lia.
  - intro H. split; [reflexivity|]. split; [lia|].
    intros i I. rewrite (proj2 (Nat.ltb_lt _ _) I). reflexivity.
Qed.

Theorem row_keep_size_rejected_iff b off len : 2 <= b -> In (off,len) (ranges b) ->
  let f := fixture b in let k := zero_keep f off len in
  accepts (zero f off len) 0 (Bytes (eof k) (byte k)) = false <->
  off = b-1 /\ len = b+2.
Proof.
  intros B R. cbv zeta. rewrite <- not_true_iff_false, accepts_keep_size_iff.
  cbn [fixture eof]. pose proof (row_extent _ _ _ B R) as [_ [_ Cross]]. lia.
Qed.

Example plan_crossing_cases :
  map fst (filter (fun '(_, (b, (off,len))) => 2*b <? off+len)
                  (combine (seq 1 (length plan)) plan)) = [7;16;25;34].
Proof. vm_compute. reflexivity. Qed.
