(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool NArith Lia.
Require Import SparseTruncate.
Import ListNotations.

(* One inode per writer. Only the acknowledged write prefix is appended;
   a refusal is represented separately from a successful empty write. *)
Definition append {A} (admitted : bool) (_position : nat) (past acknowledged : list A) :=
  if admitted then (true, past ++ acknowledged) else (false, past).
Theorem append_ignores_position {A} pos other (past acknowledged : list A) :
  append true pos past acknowledged = append true other past acknowledged.
Proof. reflexivity. Qed.
Theorem append_refusal_preserves_image {A} pos (past acknowledged : list A) :
  append false pos past acknowledged = (false,past).
Proof. reflexivity. Qed.
Theorem append_exact_eof {A} pos (past acknowledged : list A) :
  length (snd (append true pos past acknowledged)) = length past + length acknowledged.
Proof. apply length_app. Qed.

Theorem append_prefix_unchanged {A} pos (past acknowledged : list A) :
  firstn (length past) (snd (append true pos past acknowledged)) = past.
Proof. cbn; rewrite firstn_app, firstn_all, Nat.sub_diag. now rewrite app_nil_r. Qed.
Theorem append_can_join_acknowledged_batches {A} p q r (past a b : list A) :
  append true r past (a ++ b) = append true q (snd (append true p past a)) b.
Proof. cbn; now rewrite app_assoc. Qed.

Definition writer_counts : list N := [1;20;300;40000;3000000;12345]%N.
Definition sequence_from index count records :=
  (length records =? count) && forallb (fun '(i,v) => i =? v) (combine (seq index count) records).
Lemma equal_pairs a b : length a = length b ->
  forallb (fun '(i,v) => i =? v) (combine a b) = true <-> a = b.
Proof.
  revert b; induction a as [|i more IH]; intros [|v rest] L; cbn in *;
    try discriminate; [tauto|].
  rewrite andb_true_iff, Nat.eqb_eq, IH by lia. split; [intros [-> ->]; reflexivity|inversion 1; auto].
Qed.
Theorem checks_records_and_length index count records :
  sequence_from index count records = true <-> records = seq index count.
Proof.
  unfold sequence_from. rewrite andb_true_iff, Nat.eqb_eq. split.
  - intros [L E]. apply equal_pairs in E; [symmetry; exact E|now rewrite length_seq, L].
  - intros ->. rewrite length_seq. split; [reflexivity|]. apply equal_pairs; reflexivity.
Qed.
Theorem sequenced_batches index l r position :
  snd (append true position (seq index l) (seq (index+l) r)) = seq index (l+r).
Proof. cbn; symmetry; apply seq_app. Qed.

(* Reservation is a logical promise for [0, reserved_end); it is not an
   assertion about the physical map. Success and admission are separate
   from the previous coverage: growing inside a reservation still grows EOF. *)
Record reserved_file := Reserved { image : file; reserved_end : nat }.
Definition reserve (admitted keep_size : bool) requested f :=
  if admitted then Reserved
    (if keep_size then image f else resize true (Nat.max requested (eof (image f))) (image f))
    (Nat.max requested (reserved_end f)) else f.
Theorem reserve_refusal keep requested f : reserve false keep requested f = f.
Proof. reflexivity. Qed.
Theorem keep_size_preserves_eof_and_bytes requested f :
  image (reserve true true requested f) = image f.
Proof. reflexivity. Qed.
Theorem admitted_reserve_preserves_coverage keep requested f :
  reserved_end f <= reserved_end (reserve true keep requested f).
Proof. cbn; lia. Qed.
Theorem covered_growth_has_exact_eof requested f :
  eof (image f) <= requested -> requested <= reserved_end f ->
  eof (image (reserve true false requested f)) = requested /\
  reserved_end (reserve true false requested f) = reserved_end f.
Proof. cbn; intros; split; lia. Qed.
Theorem admitted_reserve_preserves_prefix keep requested f i :
  i < eof (image f) -> read (image (reserve true keep requested f)) i = read (image f) i.
Proof. intro I. destruct keep; [reflexivity|]. cbn [reserve image]. apply resize_preserves_prefix; lia. Qed.
Theorem admitted_reserve_zeroes_new_tail requested f i :
  eof (image f) <= i < requested -> read (image (reserve true false requested f)) i = Some 0.
Proof. cbn [reserve image]. intros; apply resize_zeroes_growth; lia. Qed.

(* Use binary constants for the executable observer. The specification above
   is independent of the representation used for file offsets. *)
Definition kept_end : N := 1048576.
Definition written_end : N := 262144.
Definition grown_end : N := 524288.
Definition kept := reserve true true (N.to_nat kept_end) (Reserved empty 0).
Definition written_bytes := repeat 170 (N.to_nat written_end).
Definition filled := Reserved (write 0 written_bytes (image kept)) (reserved_end kept).
Definition grown := reserve true false (N.to_nat grown_end) filled.
Lemma fill_eof : eof (image filled) = N.to_nat written_end.
Proof.
  change (eof (write 0 (repeat 170 (N.to_nat written_end)) empty) = N.to_nat written_end).
  assert (W : N.to_nat written_end <> 0) by discriminate.
  remember (N.to_nat written_end) as n eqn:E. clear E.
  destruct n; [contradiction|]. change (S (length (repeat 170 n)) = S n).
  now rewrite repeat_length.
Qed.
Lemma fill_byte i : i < N.to_nat written_end -> read (image filled) i = Some 170.
Proof.
  intro I. change (read (write 0 written_bytes empty) i = Some 170).
  assert (L : 0 <= i < 0 + length written_bytes) by (unfold written_bytes; rewrite repeat_length; lia).
  rewrite write_committed_interval by exact L.
  rewrite (nth_indep written_bytes 0 170) by lia.
  unfold written_bytes. now rewrite nth_repeat.
Qed.
Lemma written_le_grown : N.to_nat written_end <= N.to_nat grown_end.
Proof. apply Nat.compare_le_iff. rewrite <- N2Nat.inj_compare. discriminate. Qed.
Lemma grown_eof : eof (image grown) = N.to_nat grown_end.
Proof.
  change (Nat.max (N.to_nat grown_end) (eof (image filled)) = N.to_nat grown_end).
  rewrite fill_eof. apply Nat.max_l, written_le_grown.
Qed.
Theorem pinned_reservation_reuses_coverage : reserved_end grown = N.to_nat kept_end.
Proof.
  assert (K : reserved_end filled = N.to_nat kept_end).
  { change (Nat.max (N.to_nat kept_end) 0 = N.to_nat kept_end). apply Nat.max_0_r. }
  assert (W : eof (image filled) <= N.to_nat grown_end) by (rewrite fill_eof; apply written_le_grown).
  assert (C : N.to_nat grown_end <= reserved_end filled).
  { rewrite K; apply Nat.compare_le_iff. rewrite <- N2Nat.inj_compare. discriminate. }
  unfold grown. now rewrite (proj2 (covered_growth_has_exact_eof _ _ W C)).
Qed.
Definition eof_stages : list N := [0;written_end;grown_end]%N.
Theorem eof_stages_match : map N.to_nat eof_stages = map (fun f => eof (image f)) [kept;filled;grown].
Proof. change ([0;N.to_nat written_end;N.to_nat grown_end] = [0;eof (image filled);eof (image grown)]). now rewrite fill_eof, grown_eof. Qed.
Definition bytes_071 (i : N) :=
  if (i <? written_end)%N then Some 170 else if (i <? grown_end)%N then Some 0 else None.
Lemma binary_ltb a b : (a <? b)%N = (N.to_nat a <? N.to_nat b).
Proof. rewrite Nat.ltb_compare. unfold N.ltb. now rewrite N2Nat.inj_compare. Qed.
Theorem bytes_071_match i : bytes_071 i = read (image grown) (N.to_nat i).
Proof.
  unfold bytes_071. repeat rewrite binary_ltb.
  destruct (Nat.ltb_spec (N.to_nat i) (N.to_nat written_end)) as [I|I].
  - unfold grown. rewrite admitted_reserve_preserves_prefix by (now rewrite fill_eof).
    symmetry; now apply fill_byte.
  - destruct (Nat.ltb_spec (N.to_nat i) (N.to_nat grown_end)) as [J|J]; symmetry.
    + apply admitted_reserve_zeroes_new_tail. rewrite fill_eof; exact (conj I J).
    + apply read_eof. now rewrite grown_eof.
Qed.
