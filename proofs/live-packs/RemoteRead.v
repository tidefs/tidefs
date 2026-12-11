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

Inductive source := RefuseBinding | Member | Probe | MemberError.
(* The choice runs at a local pack miss after the binding check. Only a
   verified member frame can replace an otherwise eligible probe. *)
Definition choose (bound eligible recent member_ok : bool) :=
  if negb bound then RefuseBinding else
  if eligible && negb (recent && member_ok) then Probe else
  if member_ok then Member else MemberError.

(* Negative routing state is only useful for a bounded service failure.
   A missing object, a refused request or a corrupt reply is not a health
   signal for other objects on the endpoint. *)
Inductive failure := ConnectFailed | Timeout | ServiceUnavailable | Other.
Definition prefer_verified_member f :=
  match f with ConnectFailed | Timeout | ServiceUnavailable => true | Other => false end.

Definition recent_missing cut endpoint object fresh := cut && endpoint && object && fresh.

Theorem missing_object_keeps_other_probe cut endpoint fresh :
  choose true true (recent_missing cut endpoint false fresh) true = Probe.
Proof. destruct cut, endpoint, fresh; reflexivity. Qed.

Theorem missing_object_keeps_rescue cut endpoint object fresh :
  choose true true (recent_missing cut endpoint object fresh) false = Probe.
Proof. destruct cut, endpoint, object, fresh; reflexivity. Qed.

Theorem matching_missing_object_prefers_verified_member :
  choose true true (recent_missing true true true true) true = Member.
Proof. reflexivity. Qed.

Print Assumptions missing_object_keeps_other_probe.
Print Assumptions missing_object_keeps_rescue.
Print Assumptions matching_missing_object_prefers_verified_member.
Theorem service_failure_preserves_rescue f :
  choose true true (prefer_verified_member f) false = Probe.
Proof. destruct f; reflexivity. Qed.
Theorem service_unavailable_uses_verified_member eligible :
  choose true eligible (prefer_verified_member ServiceUnavailable) true = Member.
Proof. destruct eligible; reflexivity. Qed.

Theorem connect_failure_uses_verified_member eligible :
  choose true eligible (prefer_verified_member ConnectFailed) true = Member.
Proof. destruct eligible; reflexivity. Qed.

Theorem bad_binding_cannot_probe eligible recent ok :
  choose false eligible recent ok = RefuseBinding.
Proof. reflexivity. Qed.
Theorem recent_timeout_does_not_remove_damaged_member_fallback :
  choose true true true false = Probe.
Proof. reflexivity. Qed.
Theorem verified_member_avoids_recent_timeout eligible :
  choose true eligible true true = Member.
Proof. destruct eligible; reflexivity. Qed.
Theorem ineligible_request_never_probes recent ok :
  choose true false recent ok <> Probe.
Proof. destruct recent, ok; discriminate. Qed.
Local Open Scope string_scope.
Definition cut c := match c with Map=>"same_map"|Root=>"current"|Verified=>"verified" end.
Definition wire t:=match t with Success=>"ok"|Partial=>"code == 206"|ExactSize=>"got.len() == FRAME_BYTES" end.
Set Printing Width 1000000.
Redirect "read_cut_guard" Eval vm_compute in (concat " && " (map cut required)).
Redirect "read_get_guard" Eval vm_compute in (concat " && " (map wire checks)).

(* Either of two recent 404 hints may change the ordering of candidates;
   neither can make an unverified member frame eligible for publication. *)
Definition recent_pair first second := first || second.
Theorem either_recent_pack_prefers_a_verified_member first second :
  first = true \/ second = true -> choose true true (recent_pair first second) true = Member.
Proof. intros [-> | ->]; [reflexivity | destruct first; reflexivity]. Qed.
Theorem neither_hint_disables_rescue first second :
  choose true true (recent_pair first second) false = Probe.
Proof. destruct first, second; reflexivity. Qed.
Print Assumptions either_recent_pack_prefers_a_verified_member.
Print Assumptions neither_hint_disables_rescue.

(* Callers reach this ordering only after verifying the selected binding.
   Reordering uses an exact missing-pack hint, not endpoint-only failure. *)
Inductive pack_route := VerifiedMember | VerifiedLocalPack | RemoteOrRefuse.
Definition select_pack (missing member local : bool) :=
  if missing && member then VerifiedMember else
  if local then VerifiedLocalPack else
  if member then VerifiedMember else RemoteOrRefuse.
Theorem member_first_skips_open local : select_pack true true local = VerifiedMember.
Proof. reflexivity. Qed.
Theorem failed_member_preserves_pack_options hint local :
  select_pack hint false local = if local then VerifiedLocalPack else RemoteOrRefuse.
Proof. destruct hint, local; reflexivity. Qed.
Theorem unrelated_pack_still_first member : select_pack false member true = VerifiedLocalPack.
Proof. destruct member; reflexivity. Qed.
Print Assumptions member_first_skips_open.
Print Assumptions failed_member_preserves_pack_options.
Print Assumptions unrelated_pack_still_first.

(* The locally checked prefix can offer one optional candidate. A missing
   piece with an eligible remote frame supersedes that offer; a missing
   piece without one refuses the read. No prefix bytes leave this scan. *)
Inductive piece := Local | Optional | Required | Unrecoverable.
Inductive plan := LocalReply | Fetch (ordinal : nat) | RefuseRead.
Fixpoint select (ordinal : nat) (preferred : plan) (pieces : list piece) : plan :=
  match pieces with
  | [] => preferred
  | Local :: rest => select (S ordinal) preferred rest
  | Optional :: rest =>
      select (S ordinal) (match preferred with LocalReply => Fetch ordinal | _ => preferred end) rest
  | Required :: _ => Fetch ordinal
  | Unrecoverable :: _ => RefuseRead
  end.

Theorem required_overrides_earlier_offer first preferred prefix suffix :
  Forall (fun p => p = Local \/ p = Optional) prefix ->
  select first preferred (prefix ++ Required :: suffix) = Fetch (first + List.length prefix).
Proof.
  intros H. revert first preferred. induction H as [|p prefix [Hp|Hp] _ IH];
    intros first preferred; simpl; try subst p; simpl; rewrite ?IH, ?Nat.add_succ_r, ?Nat.add_0_r; reflexivity.
Qed.

Theorem no_offer_can_skip_unrecoverable first preferred prefix suffix :
  Forall (fun p => p = Local \/ p = Optional) prefix ->
  select first preferred (prefix ++ Unrecoverable :: suffix) = RefuseRead.
Proof.
  intros H. revert first preferred. induction H as [|p prefix [Hp|Hp] _ IH];
    intros first preferred; simpl; try subst p; simpl; auto.
Qed.

Print Assumptions required_overrides_earlier_offer.
Print Assumptions no_offer_can_skip_unrecoverable.
