(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Lia PeanoNat Strings.String.
Import ListNotations.
(* Header and canonical frames occupy one block each. A pack's authenticated
   count, not the new-write target, governs every range read. *)
Definition body_slot count slot := slot <? count.
Definition offset slot := (S slot)*4096.
Theorem inside_object count slot : body_slot count slot=true ->
  4096 <= offset slot /\ offset slot+4096 <= offset count.
Proof. unfold body_slot,offset; rewrite Nat.ltb_lt;lia. Qed.
Theorem distinct_slots_disjoint a b : a<b -> offset a+4096<=offset b.
Proof. unfold offset;lia. Qed.
Theorem beyond_body_refused count slot : count<=slot -> body_slot count slot=false.
Proof. apply Nat.ltb_ge. Qed.
Inductive check := Owner | Root | Volume.
Definition required := [Owner;Root;Volume].
Definition current (holds:check->bool) := forallb holds required.
Theorem install_exact holds : current holds=true <-> forall c,holds c=true.
Proof. unfold current;rewrite forallb_forall;split;intros H c;[ apply H;destruct c;simpl;auto | intros Hin;apply H ]. Qed.
(* A side copy supplies payload only under the current trusted identity and a
   successful verifier. A stale or broken destination cannot grant local reuse. *)
Definition choose current_frame (entry:option (nat*nat)) (verify:nat->nat->bool) :=
  match entry with Some (expected,bytes) => if (expected =? current_frame) && verify expected bytes then Some bytes else None | None=>None end.
Theorem copy_read_sound f e ok b : choose f e ok=Some b -> ok f b=true.
Proof. destruct e as [[r x]|];simpl;try discriminate;destruct ((r =? f) && ok r x) eqn:E;try discriminate;intro H;inversion H;subst. apply andb_true_iff in E as [R B];apply Nat.eqb_eq in R;now subst. Qed.
Local Open Scope string_scope.
Definition rustcheck c := match c with Owner=>"same"|Root=>"exact"|Volume=>"self.id == v.id" end.
Definition cut_guard := concat " && " (map rustcheck required).
Set Printing Width 1000000.
Redirect "pack_cut_guard" Eval vm_compute in cut_guard.
