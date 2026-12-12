(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Bool Strings.String.
Import ListNotations.
(* Reply status is not authenticity. A successful frame verifier binds the
   payload to the request's captured reference, independently of the server.
   Returning a partial request assembled across two cuts is not allowed. *)
Inductive check := Map | Root | Verified.
Definition required := [Map;Root;Verified].
Definition admit (h:check->bool) := forallb h required.
Theorem complete h : admit h=true <-> forall c,h c=true.
Proof. unfold admit;rewrite forallb_forall;split;intros H c;[ apply H;destruct c;simpl;auto | intros Hin;apply H ]. Qed.
Theorem one_cut {A} (captured observed current:A) h :
 (h Map=true -> h Root=true -> captured=current) ->
 (h Verified=true -> observed=captured) ->
 (if admit h then observed else current)=current.
Proof. intros M V;destruct (admit h) eqn:E;auto. rewrite (V ((proj1 (complete h) E) Verified));apply M;apply (proj1 (complete h) E). Qed.
Inductive transport := Success | Partial | ExactSize.
Definition checks := [Success;Partial;ExactSize].
Definition reply (h:transport->bool):=forallb h checks.
Lemma response_bound h : reply h=true -> h Success=true /\ h Partial=true /\ h ExactSize=true.
Proof. unfold reply,checks;simpl;rewrite !andb_true_iff;tauto. Qed.

(* A remote request is needed only after both local candidates fail. *)
Inductive source := RefuseBinding | LocalPack | Member | Probe | MemberError.
Definition choose (bound eligible pack_ok member_ok : bool) :=
  if negb bound then RefuseBinding else
  if pack_ok then LocalPack else
  if member_ok then Member else
  if eligible then Probe else MemberError.

Theorem probe_requires_both_local_failures bound eligible pack member :
  choose bound eligible pack member = Probe <->
    bound = true /\ eligible = true /\ pack = false /\ member = false.
Proof. destruct bound, eligible, pack, member; simpl; intuition discriminate. Qed.
Print Assumptions probe_requires_both_local_failures.

(* Both adjacent frames are individually necessary; a reply is usable
   only after both expected frames have been verified. *)
Definition pair_needed bound adjacent pack_a member_a pack_b member_b :=
  bound && adjacent && negb (pack_a || member_a || pack_b || member_b).
Definition accept_pair transport exact_cut verified_a verified_b :=
  transport && exact_cut && verified_a && verified_b.
Theorem pair_needs_two_local_failures bound adjacent pa ma pb mb :
  pair_needed bound adjacent pa ma pb mb = true ->
  bound = true /\ adjacent = true /\ pa = false /\ ma = false /\ pb = false /\ mb = false.
Proof. destruct bound, adjacent, pa, ma, pb, mb; simpl; intuition discriminate. Qed.
Theorem pair_cannot_publish_half transport exact_cut va vb :
  accept_pair transport exact_cut va vb = true ->
  exact_cut = true /\ va = true /\ vb = true.
Proof. destruct transport, exact_cut, va, vb; simpl; intuition discriminate. Qed.
Print Assumptions pair_needs_two_local_failures.
Print Assumptions pair_cannot_publish_half.

Local Open Scope string_scope.
Definition cut c := match c with Map=>"same_map"|Root=>"current"|Verified=>"verified" end.
Definition wire t:=match t with Success=>"ok"|Partial=>"code == 206"|ExactSize=>"got.len() == expected_len" end.
Set Printing Width 1000000.
Redirect "read_cut_guard" Eval vm_compute in (concat " && " (map cut required)).
Redirect "read_get_guard" Eval vm_compute in (concat " && " (map wire checks)).
