(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith.PeanoNat Lia.
Require ImageRange.
Import ListNotations.
(* A block number has no byte address without its unit. Check units before
   calling the image. Disk bounds and actual writes are decided by the core. *)
Definition admit unit supplied bytes := (0 <? unit) && (unit =? supplied) &&
 (0 <? bytes) && (bytes mod unit =? 0).
(* Rust checks these in order, so its remainder guard never sees zero. *)
Inductive input := NonzeroUnit | SameUnit | Nonempty | WholeBlocks.
Definition inputs := [NonzeroUnit;SameUnit;Nonempty;WholeBlocks].
Definition input_holds unit supplied bytes c := match c with
 | NonzeroUnit=>0<?unit | SameUnit=>unit=?supplied | Nonempty=>0<?bytes | WholeBlocks=>bytes mod unit=?0 end.
Lemma admission_lowering unit supplied bytes :
 forallb (input_holds unit supplied bytes) inputs = admit unit supplied bytes.
Proof. change ((0<?unit) && ((unit=?supplied) && ((0<?bytes) && ((bytes mod unit=?0) && true))) =
 (((0<?unit) && (unit=?supplied)) && (0<?bytes)) && (bytes mod unit=?0)).
 now destruct (0<?unit),(unit=?supplied),(0<?bytes),(bytes mod unit=?0). Qed.
Lemma admitted_address unit supplied bytes start : admit unit supplied bytes=true ->
 start*unit=start*supplied /\ 0<bytes /\ bytes=(bytes/unit)*unit.
Proof. unfold admit;rewrite !andb_true_iff,!Nat.ltb_lt,!Nat.eqb_eq;intros [[[H ->] B] R].
 split;auto. split;auto. pose proof (Nat.div_mod bytes supplied ltac:(lia));nia. Qed.
Inductive check := IsWrite | SameRange | SameBytes | Plain | NewEpoch.
Definition checks := [IsWrite;SameRange;SameBytes;Plain;NewEpoch].
Definition good (e:check->bool) := forallb e checks.
Lemma good_exact e : good e=true <-> forall c,e c=true.
Proof. unfold good;rewrite forallb_forall;split;[intros H c;apply H;destruct c;cbn;tauto|auto]. Qed.
Inductive event := WriteMedia | Flush.
Definition run unit supplied bytes done (e:check->bool) (fua synced:bool) : list event * bool :=
 if admit unit supplied bytes then if done && good e then
   if fua then ([WriteMedia;Flush],synced) else ([WriteMedia],true)
 else ([WriteMedia],false) else ([],false).
Theorem wrong_unit unit supplied bytes done e fua synced : unit<>supplied ->
 run unit supplied bytes done e fua synced=([],false).
Proof. intro H;unfold run,admit;apply Nat.eqb_neq in H;rewrite H;destruct (0<?unit);reflexivity. Qed.
Theorem success unit supplied bytes done e fua synced : snd (run unit supplied bytes done e fua synced)=true <->
 admit unit supplied bytes=true /\ done=true /\ (forall c,e c=true) /\ (fua=true -> synced=true).
Proof. rewrite <-good_exact;unfold run;destruct (admit _ _ _),done,(good e),fua,synced;cbn;intuition congruence. Qed.
Theorem no_flush_without_receipt unit supplied bytes done e fua synced :
 (done=false \/ exists c,e c=false) -> ~In Flush (fst (run unit supplied bytes done e fua synced)).
Proof. intros H;assert (done && good e=false) as B.
 { destruct (done && good e) eqn:B;auto. apply andb_true_iff in B as [D G]. rewrite good_exact in G. destruct H as [X|[c X]];[congruence|specialize (G c);congruence]. }
 unfold run;rewrite B;destruct (admit _ _ _);cbn;intuition discriminate. Qed.
(* In the lowering, [rows] is only the new suffix. [usable] records exact
   dirty bytes and an epoch neither invalidated nor already flushed. *)
Lemma new_epoch_exact previous fresh wanted extent :
 ImageRange.confirms wanted extent (skipn (length previous) (previous++fresh))=true <->
 exists k,wanted=Some k /\ fresh=[ImageRange.Row k extent true].
Proof. rewrite ImageRange.only_new;apply ImageRange.confirms_exact. Qed.
