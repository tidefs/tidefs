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

(* Reuse one checked descriptor only within a request. The pin denotes
   the exact pack receipt and its owning directory, not just a pathname.
   A selected row still has its own slot bound and frame verifier. *)
Definition read_checked pin pack (opened : nat * nat * nat) slot body expected verify :=
  let '(opened_pin, opened_pack, count) := opened in
  if (pin =? opened_pin) && (pack =? opened_pack) && body_slot count slot
  then choose expected body verify else None.
Theorem checked_pack_read_exact pin pack p id count slot body expected verify bytes :
  read_checked pin pack (p,id,count) slot body expected verify = Some bytes ->
  pin=p /\ pack=id /\ slot<count /\ verify expected bytes=true.
Proof.
  unfold read_checked. destruct ((pin =? p) && (pack =? id) && body_slot count slot) eqn:H;
    [|discriminate]. unfold body_slot in H.
  rewrite !andb_true_iff, !Nat.eqb_eq, Nat.ltb_lt in H.
  intro R. apply copy_read_sound in R. tauto.
Qed.
(* A prefetched position names the exact next logical row and its slot.
   Each consumer still runs checked_pack_read_exact. *)
Definition span_row first ord last start count i :=
  i < 8 /\ ord = first+i /\ ord <= last /\ start+i < count.
Theorem span_row_is_requested_and_inside first ord last start count i :
  span_row first ord last start count i ->
  first <= ord <= last /\
  offset start <= offset (start+i) /\ offset (start+i)+4096 <= offset count.
Proof. unfold span_row, offset; lia. Qed.

Definition span_read (complete:bool) pin pack opened slot body expected verify :=
  if complete then read_checked pin pack opened slot body expected verify else None.
Theorem failed_span_supplies_no_bytes pin pack opened slot body expected verify :
  span_read false pin pack opened slot body expected verify = None.
Proof. reflexivity. Qed.

Local Open Scope string_scope.
Definition rustcheck c := match c with Owner=>"same"|Root=>"exact"|Volume=>"self.id == v.id" end.
Definition cut_guard := concat " && " (map rustcheck required).
Set Printing Width 1000000.
Redirect "pack_cut_guard" Eval vm_compute in cut_guard.
