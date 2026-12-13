(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat Lia.

(* The connection authenticates the peer; it carries no grant or authority.
   Each complete frame is submitted through the unchanged edit admission.
   [digest] abstracts the full framed request including the pending operands. *)
Definition edit_frame auth complete previous round used limit :=
  auth && complete && (previous <? round) && (used <? limit).
Definition serve_edit auth complete previous round used limit fresh admitted :=
  edit_frame auth complete previous round used limit && fresh && admitted.

Theorem edit_stream_needs_fresh_authority auth complete previous round used limit fresh admitted :
  serve_edit auth complete previous round used limit fresh admitted = true ->
  auth = true /\ complete = true /\ previous < round /\ used < limit /\
  fresh = true /\ admitted = true.
Proof.
  unfold serve_edit, edit_frame. repeat rewrite andb_true_iff.
  rewrite !Nat.ltb_lt. tauto.
Qed.

(* Transport does not mutate, resequence, or resubmit the pending operands.
   Its one receive either returns the exact decision or drops the stream;
   only the existing queue may later send the same pending operation. *)
Inductive exchange := Unknown | Refused | Decided.
Definition finish_edit complete peer_exact round reply_round digest reply_digest (decided : bool) :=
  if complete && peer_exact && (round =? reply_round) && (digest =? reply_digest)
  then if decided then Decided else Refused else Unknown.
Definition keep_edit_stream result remaining young idle :=
  match result with Decided => remaining && young && idle | _ => false end.

Theorem edit_stream_keeps_only_exact_decision complete peer_exact round reply_round digest reply_digest
  decided remaining young idle :
  keep_edit_stream (finish_edit complete peer_exact round reply_round digest reply_digest decided)
    remaining young idle = true ->
  complete = true /\ peer_exact = true /\ round = reply_round /\ digest = reply_digest /\
  decided = true /\ remaining = true /\ young = true /\ idle = true.
Proof.
  unfold keep_edit_stream, finish_edit.
  destruct (complete && peer_exact && (round =? reply_round) && (digest =? reply_digest)) eqn:E;
    [|discriminate].
  destruct decided; [|discriminate].
  repeat rewrite andb_true_iff in *. rewrite !Nat.eqb_eq in E. tauto.
Qed.

Theorem edit_stream_lost_reply_is_unknown peer_exact round reply_round digest reply_digest decided :
  finish_edit false peer_exact round reply_round digest reply_digest decided = Unknown.
Proof. reflexivity. Qed.

(* The voter starts its idle timer after sending the reply. Count the
   client's reuse budget from the start of the preceding send. At the
   decision to reuse, the idle cutoff still lies ahead, regardless of
   reply latency. The next frame might itself be delayed or lost. *)
Definition recent_send sent now budget := now <? sent + budget.

Theorem edit_reuse_precedes_idle_cutoff result remaining young sent replied now client server :
  sent <= replied -> client <= server ->
  keep_edit_stream result remaining young (recent_send sent now client) = true ->
  now + (server - client) < replied + server.
Proof.
  unfold keep_edit_stream, recent_send. destruct result; try discriminate.
  rewrite andb_true_iff, Nat.ltb_lt. lia.
Qed.
