(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith.NArith Bool.Bool Lia.
Open Scope N_scope.

(* One verified and immutable local attachment. FLUSH is a vacuous barrier
   for this cut, not permission to acknowledge a different writer's work. *)
Record request := Q { opcode:N; sector:N; input:N; output:N; capacity:N; flush:bool }.
Definition readable q := opcode q=0 /\ input q=0 /\ 0<output q /\ output q<=131072 /\
  output q mod 512=0 /\ sector q*512+output q<=capacity q.
Definition identifiable q := opcode q=8 /\ sector q=0 /\ input q=0 /\ output q=20.
Definition flushable q := opcode q=4 /\ flush q=true /\ sector q=0 /\ input q=0 /\ output q=0.
Inductive atom := InOp | OutOp | FlushOp | IdOp | EmptyInput | Positive | Bounded | Aligned | Fits | Enabled | SectorZero | EmptyOutput | IdSize.
Definition holds q a := match a with
| InOp=>opcode q =? 0 | OutOp=>opcode q =? 1 | FlushOp=>opcode q =? 4 | IdOp=>opcode q =? 8
| EmptyInput=>input q =? 0 | Positive=>0 <? output q | Bounded=>output q <=? 131072
| Aligned=>output q mod 512 =? 0 | Fits=>sector q*512+output q <=? capacity q
| Enabled=>flush q | SectorZero=>sector q =? 0 | EmptyOutput=>output q =? 0 | IdSize=>output q =? 20 end.
Inductive choice := ReadData | Identity | FlushOK | IoError | Unsupported.
Inductive rule := Yield (c:choice) | Test (a:atom) (yes no:rule).
Fixpoint all (xs:list atom) yes no := match xs with nil=>yes | cons a rest=>Test a (all rest yes no) no end.
From Stdlib Require Import Lists.List.
Import ListNotations.
Definition policy := let io := Yield IoError in let unsup := Yield Unsupported in
  Test InOp (all [EmptyInput;Positive;Bounded;Aligned;Fits] (Yield ReadData) io)
  (Test OutOp io (Test FlushOp (Test Enabled (all [SectorZero;EmptyInput;EmptyOutput] (Yield FlushOK) io) unsup)
  (Test IdOp (all [SectorZero;EmptyInput;IdSize] (Yield Identity) io) unsup))).
Fixpoint eval q r := match r with Yield c=>c | Test a yes no=>if holds q a then eval q yes else eval q no end.
Definition read_ok q := (input q =? 0) && (0 <? output q) && (output q <=? 131072) &&
  (output q mod 512 =? 0) && (sector q*512+output q <=? capacity q).
Lemma all_read q no : eval q (all [EmptyInput;Positive;Bounded;Aligned;Fits] (Yield ReadData) no) =
  if read_ok q then ReadData else eval q no.
Proof. unfold read_ok; cbn [eval holds all].
  destruct (input q =? 0), (0 <? output q), (output q <=? 131072),
    (output q mod 512 =? 0), (sector q*512+output q <=? capacity q); reflexivity. Qed.
Lemma read_ok_iff q : read_ok q=true <-> input q=0 /\ 0<output q /\ output q<=131072 /\ output q mod 512=0 /\ sector q*512+output q<=capacity q.
Proof. unfold read_ok; rewrite !andb_true_iff,!N.eqb_eq,!N.ltb_lt,!N.leb_le. tauto. Qed.
Lemma never_read_flush_id q : eval q (Test OutOp (Yield IoError)
  (Test FlushOp (Test Enabled (all [SectorZero;EmptyInput;EmptyOutput] (Yield FlushOK) (Yield IoError)) (Yield Unsupported))
  (Test IdOp (all [SectorZero;EmptyInput;IdSize] (Yield Identity) (Yield IoError)) (Yield Unsupported)))) <> ReadData.
Proof. cbn [eval all]; repeat match goal with |- context [if ?c then _ else _] => destruct c end; discriminate. Qed.
Theorem read_exact q : eval q policy=ReadData <-> readable q.
Proof. unfold policy, readable. unfold eval at 1; fold eval. rewrite all_read; cbn [holds]. destruct (opcode q =? 0) eqn:K.
  - apply N.eqb_eq in K. destruct (read_ok q) eqn:R; [apply read_ok_iff in R; tauto|].
    split; [discriminate|intros [_ H]; apply read_ok_iff in H; congruence].
  - apply N.eqb_neq in K. split; [intro H; exfalso; exact (never_read_flush_id q H)|tauto]. Qed.

Lemma all_test q xs yes no : eval q (all xs yes no) =
  if forallb (holds q) xs then eval q yes else eval q no.
Proof. induction xs as [|a xs IH]; cbn [all eval forallb]; [reflexivity|].
  destruct (holds q a); simpl; auto. Qed.
Lemma decode_policy q : eval q policy =
  if opcode q =? 0 then if read_ok q then ReadData else IoError else
  if opcode q =? 1 then IoError else
  if opcode q =? 4 then if flush q then if (sector q =? 0) && (input q =? 0) && (output q =? 0) then FlushOK else IoError else Unsupported else
  if opcode q =? 8 then if (sector q =? 0) && (input q =? 0) && (output q =? 20) then Identity else IoError else Unsupported.
Proof. unfold policy. cbn [eval]. rewrite all_read, !all_test. cbn [holds forallb eval].
  rewrite !andb_true_r,!andb_assoc. reflexivity. Qed.
Ltac split_op := repeat match goal with |- context [if ?c then _ else _] => destruct c eqn:? end.
Ltac reflect_guards := repeat match goal with
| H : (_ && _)%bool = true |- _ => apply andb_true_iff in H; destruct H
| H : (_ && _)%bool = false |- _ => apply andb_false_iff in H; destruct H
| H : (_ =? _) = true |- _ => apply N.eqb_eq in H
| H : (_ =? _) = false |- _ => apply N.eqb_neq in H end.
Theorem id_exact q : eval q policy = Identity <-> identifiable q.
Proof. rewrite decode_policy. unfold identifiable; split_op; reflect_guards; intuition congruence. Qed.
Theorem flush_exact q : eval q policy = FlushOK <-> flushable q.
Proof. rewrite decode_policy. unfold flushable; split_op; reflect_guards; intuition congruence. Qed.
Theorem write_refused q : opcode q=1 -> eval q policy=IoError.
Proof. intro H; rewrite decode_policy,H; reflexivity. Qed.
Theorem unknown_refused q : opcode q<>0 -> opcode q<>1 -> opcode q<>4 -> opcode q<>8 -> eval q policy=Unsupported.
Proof. intros; rewrite decode_policy; split_op; reflect_guards; congruence. Qed.

(* The executable widens both operands before arithmetic. Bounds below are
   over N, so narrowing the admitted start and length loses no high bits. *)
Theorem widened_end_fits sector len : sector < 2^64 -> len < 2^64 -> sector*512+len < 2^128.
Proof. intros S L; change (sector < 18446744073709551616) in S; change (len < 18446744073709551616) in L;
 change (sector*512+len < 340282366920938463463374607431768211456); lia. Qed.
Theorem read_casts_exact q : eval q policy=ReadData -> capacity q < 2^64 ->
 sector q*512 < 2^64 /\ output q < 2^32.
Proof. rewrite read_exact. unfold readable; intros [_ [_ [Pos [Bound [_ Fits]]]]] Cap.
 split;[lia|change (output q < 4294967296);lia]. Qed.
