(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Lia Strings.String.
Import ListNotations.
Local Open Scope N_scope.
Record span := S { lo:N; hi:N }.
Definition covers s p := lo s<=p<hi s.
Definition overlaps a b := (lo a <? hi b) && (lo b <? hi a).
Definition outside rs s := forallb (fun t=>negb (overlaps s t)) rs.
Definition pair_ok a b := forallb (outside b) a.
Lemma separate_points a b p : overlaps a b=false -> covers a p -> ~covers b p.
Proof. unfold overlaps,covers;rewrite andb_false_iff,!N.ltb_ge;lia. Qed.
Lemma outside_exact rs s : outside rs s=true <-> forall t, In t rs -> overlaps s t=false.
Proof. unfold outside;rewrite forallb_forall;split;intros H t I;specialize(H t I);now apply negb_true_iff. Qed.
Theorem setup_separates_tables a b s t p : pair_ok a b=true -> In s a -> In t b -> covers s p -> ~covers t p.
Proof. unfold pair_ok;rewrite forallb_forall;intros H A B;apply separate_points;apply (proj1 (outside_exact _ _) (H s A));assumption. Qed.
Theorem admitted_payload_touches_neither_table a b s t p : outside (a++b) s=true -> In t a \/ In t b -> covers s p -> ~covers t p.
Proof. intros H I;apply separate_points;apply (proj1 (outside_exact _ _) H);now apply in_or_app. Qed.
(* Pin identity and both layouts once. No turn takes a replacement map. A
   rejected pre-bind check keeps the pin; a bound failure loses the session. *)
Record pin := Pin { region:N; requests:list span; hiprio:list span }.
Inductive turn := WrongBase | Stopped | Uncertain.
Definition finish (p:option pin) event := match event with Uncertain=>None | _=>p end.
Theorem retained_pin_never_changes history p q : fold_left finish history (Some p)=Some q -> p=q.
Proof.
 assert (C:forall xs, fold_left finish xs None=None).
 { induction xs as [|e xs IH];[reflexivity|];cbn;destruct e;exact IH. }
 induction history as [|e xs IH];cbn;[congruence|];destruct e;cbn;try apply IH;rewrite C;discriminate.
Qed.
Theorem closed_never_rebinds history : fold_left finish history None=None.
Proof. induction history as [|e xs IH];cbn;[reflexivity|];destruct e;exact IH. Qed.
Inductive cmp := LeftStartBeforeRightEnd | RightStartBeforeLeftEnd.
Definition eval a b c := match c with LeftStartBeforeRightEnd=>lo a <? hi b | RightStartBeforeLeftEnd=>lo b <? hi a end.
Definition tests := [LeftStartBeforeRightEnd;RightStartBeforeLeftEnd].
Theorem overlap_program_exact a b : forallb (eval a b) tests=overlaps a b.
Proof. unfold tests,overlaps;cbn;rewrite andb_true_r;reflexivity. Qed.
Open Scope string_scope.
Definition token c := match c with LeftStartBeforeRightEnd=>"a.start < b.end" | RightStartBeforeLeftEnd=>"b.start < a.end" end.
Redirect "overlap" Eval vm_compute in String.concat " && " (List.map token tests).
