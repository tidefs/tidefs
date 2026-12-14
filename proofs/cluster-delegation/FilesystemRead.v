(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat List Lia.

(* The authority barrier precedes a single observation of grant, cursor,
   selected namespace and bytes. A verified miss is not a transport refusal. *)
Inductive observation := Missing | Found (inode size : nat).
Definition observe majority writer root expected verified (value : observation) :=
  if majority && writer && (root =? expected) && verified then Some value else None.
Definition publish open exact (value : option observation) :=
  if open && exact then value else None.

Theorem filesystem_observation_requires_majority_and_exact_selected_root majority writer root expected verified value output :
  observe majority writer root expected verified value = Some output ->
  majority = true /\ writer = true /\ root = expected /\ verified = true /\ output = value.
Proof.
  unfold observe. destruct (majority && writer && (root =? expected) && verified) eqn:E; [|discriminate].
  repeat rewrite andb_true_iff in E. destruct E as [[[A B] C] D].
  apply Nat.eqb_eq in C. intros H. inversion H. auto.
Qed.

Theorem filesystem_recall_or_wrong_reply_prevents_publication open exact value output :
  publish open exact value = Some output -> open = true /\ exact = true /\ value = Some output.
Proof.
  unfold publish. destruct (open && exact) eqn:E; [|discriminate].
  apply andb_true_iff in E. tauto.
Qed.

(* The selected inode table is ordered and has unique keys. A failed
   frame is None. A missing inode is a successful scan with no range.
   Model the digest comparison separately from decoding each frame. *)
Section InodeRange.
Variable wanted offset count : nat.
Definition inode_row := (nat * list nat)%type.
Definition selected_row (row : inode_row) := fst row =? wanted.
Definition payload_range (row : inode_row) := firstn count (skipn offset (snd row)).

Fixpoint scan_range (rows : list (option inode_row)) : option (option (list nat)) :=
  match rows with
  | nil => Some None
  | None :: _ => None
  | Some row :: rest =>
      match scan_range rest with
      | None => None
      | Some later => Some (if selected_row row then Some (payload_range row) else later)
      end
  end.
Definition checked_range root expected rows :=
  if root =? expected then scan_range rows else None.

Theorem verified_range_matches_lookup root expected rows :
  checked_range root expected (map (@Some inode_row) rows) =
    if root =? expected then Some (option_map payload_range (find selected_row rows)) else None.
Proof.
  unfold checked_range. destruct (root =? expected); [|reflexivity].
  induction rows as [|r rs IH]; simpl; [reflexivity|].
  rewrite IH. now destruct (selected_row r).
Qed.

Theorem failed_frame_discards_range root expected prefix suffix :
  checked_range root expected (prefix ++ None :: suffix) = None.
Proof.
  unfold checked_range. destruct (root =? expected); [|reflexivity].
  induction prefix as [|[r|] rest IH]; simpl; auto. now rewrite IH.
Qed.
End InodeRange.

(* Placements include the full frame reference and allocation identity.
   SharedFrame.occupied_exact rejects conflicting uses of one offset.
   Each mark belongs to this request alone. The hash pass authenticates
   the selected placements; the remainder can include older versions. *)
Section RetainedData.
Context {Placement : Type}.
Variable eq_place : forall p q : Placement, {p = q} + {p <> q}.
Variable fresh : Placement -> bool.
Definition remaining (marked selected : list Placement) :=
  filter (fun p => if in_dec eq_place p selected then false else true) marked.

Theorem split_verification_exact marked selected :
  incl selected marked ->
  (forallb fresh selected && forallb fresh (remaining marked selected)) = true <->
  forallb fresh marked = true.
Proof.
  intro H. rewrite andb_true_iff. repeat rewrite forallb_forall.
  unfold remaining. split.
  - intros [S R] p Hp. destruct (in_dec eq_place p selected) as [Hin|Hout].
    + now apply S.
    + apply R. apply filter_In. split; [assumption|].
      destruct (in_dec eq_place p selected); congruence.
  - intro M. split.
    + intros p Hp. apply M. now apply H.
    + intros p Hp. apply filter_In in Hp. apply M. tauto.
Qed.

Theorem no_second_selected_read marked selected p :
  In p selected -> ~ In p (remaining marked selected).
Proof.
  intros Hin Hp. unfold remaining in Hp. apply filter_In in Hp as [_ F].
  destruct (in_dec eq_place p selected); congruence.
Qed.
End RetainedData.

(* The ordered table has one row for the target. A row includes the
   inode number, length and bytes. Fork the digest state at that row.
   None in the suffix denotes a failed verification, not an omitted row. *)
Section EditDigest.
Context {Digest Row : Type}.
Variable add : Digest -> Row -> Digest.
Fixpoint hash_suffix (current proposed : Digest) (rows : list (option Row)) :=
  match rows with
  | nil => Some (current, proposed)
  | None :: _ => None
  | Some row :: rest => hash_suffix (add current row) (add proposed row) rest
  end.

Lemma same_suffix_both_digests rows current proposed :
  hash_suffix current proposed (map (@Some Row) rows) =
  Some (fold_left add rows current, fold_left add rows proposed).
Proof. revert current proposed. induction rows; simpl; auto. Qed.

Theorem edit_digest_matches_separate_walks seed prefix old edited suffix :
  let checkpoint := fold_left add prefix seed in
  hash_suffix (add checkpoint old) (add checkpoint edited) (map (@Some Row) suffix) =
  Some (fold_left add (prefix ++ old :: suffix) seed,
        fold_left add (prefix ++ edited :: suffix) seed).
Proof.
  cbn zeta. rewrite same_suffix_both_digests, !fold_left_app. reflexivity.
Qed.

Theorem failed_suffix_discards_both current proposed prefix suffix :
  hash_suffix current proposed (prefix ++ None :: suffix) = None.
Proof.
  revert current proposed. induction prefix as [|[row|] rest IH]; simpl; auto.
Qed.
End EditDigest.

(* Share storage only after a fresh, successful observation. *)
Section DirectoryCapture.
Context {Rows : Type} (eq_rows : forall a b : Rows, {a = b} + {a <> b}).

Definition capture (fresh : option Rows) (previous : Rows) :=
  match fresh with
  | Some rows => Some (if eq_rows previous rows then previous else rows)
  | None => None
  end.

Theorem shared_directory_preserves_fresh_rows fresh previous :
  capture fresh previous = fresh.
Proof. destruct fresh as [rows|]; cbn; [destruct (eq_rows previous rows); congruence|reflexivity]. Qed.

Definition directory_page (quorum : bool) (captured : Rows) :=
  if quorum then Some captured else None.

Theorem shared_directory_cannot_serve_without_quorum captured :
  directory_page false captured = None.
Proof. reflexivity. Qed.
End DirectoryCapture.

Print Assumptions shared_directory_preserves_fresh_rows.
Print Assumptions shared_directory_cannot_serve_without_quorum.

(* Both operands come from one verified namespace. A capture and two
   separately selected observations are not inputs. *)
Section RenamePreflight.
Variable lookup : nat -> nat -> option nat. (* selected root, name *)
Inductive rename_plan := NoSource | Alias | Occupied | Move.
Definition classify source target :=
  match source, target with
  | None, _ => NoSource
  | Some a, Some b => if a =? b then Alias else Occupied
  | Some _, None => Move
  end.
Definition rename_operands majority writer root expected verified from to :=
  if majority && writer && (root =? expected) && verified
  then Some (lookup root from, lookup root to) else None.
Theorem rename_operands_match_selected_view majority writer root expected verified from to pair :
  rename_operands majority writer root expected verified from to = Some pair ->
  majority = true /\ writer = true /\ root = expected /\ verified = true /\
  pair = (lookup expected from, lookup expected to).
Proof.
  unfold rename_operands.
  destruct (majority && writer && (root =? expected) && verified) eqn:E; [|discriminate].
  repeat rewrite andb_true_iff in E. destruct E as [[[A B] C] D].
  apply Nat.eqb_eq in C. subst root. intros [= <-]. now repeat split.
Qed.
Definition rename_preflight majority writer root expected verified from to :=
  option_map (fun pair => classify (fst pair) (snd pair))
    (rename_operands majority writer root expected verified from to).
Theorem rename_preflight_uses_one_selected_view majority writer root expected verified from to plan :
  rename_preflight majority writer root expected verified from to = Some plan ->
  majority = true /\ writer = true /\ root = expected /\ verified = true /\
  plan = classify (lookup expected from) (lookup expected to).
Proof.
  unfold rename_preflight.
  destruct (rename_operands majority writer root expected verified from to) as [pair|] eqn:E;
    [|discriminate].
  apply rename_operands_match_selected_view in E as (M & W & R & V & ->).
  intros [= <-]. now repeat split.
Qed.
Theorem rename_preflight_move_never_replaces source target :
  classify source target = Move -> exists inode, source = Some inode /\ target = None.
Proof.
  destruct source as [a|], target as [b|]; simpl; try discriminate.
  - now destruct (a =? b).
  - intro H. now exists a.
Qed.
End RenamePreflight.

(* The connection carries only authenticated framing. The server spends an
   increasing request number from a fixed budget before asking for a fresh
   observation. A missing/truncated/uncertain reply cannot re-enter the pool. *)
Definition observation_frame previous round used limit :=
  (previous <? round) && (used <? limit).
Definition keep_observation_stream complete exact open := complete && exact && open.
Definition stream_observe authenticated previous round used limit majority writer root expected verified value :=
  if authenticated && observation_frame previous round used limit
  then observe majority writer root expected verified value else None.

Theorem observation_stream_needs_fresh_authority authenticated previous round used limit majority writer root expected verified value output :
  stream_observe authenticated previous round used limit majority writer root expected verified value = Some output ->
  authenticated = true /\ previous < round /\ used < limit /\
  majority = true /\ writer = true /\ root = expected /\ verified = true /\ output = value.
Proof.
  unfold stream_observe, observation_frame.
  destruct (authenticated && ((previous <? round) && (used <? limit))) eqn:E; [|discriminate].
  repeat rewrite andb_true_iff in E. destruct E as [A [B C]].
  apply Nat.ltb_lt in B. apply Nat.ltb_lt in C.
  intro H. apply filesystem_observation_requires_majority_and_exact_selected_root in H.
  tauto.
Qed.

Theorem observation_stream_discards_incomplete_or_recalled complete exact open :
  keep_observation_stream complete exact open = true ->
  complete = true /\ exact = true /\ open = true.
Proof.
  unfold keep_observation_stream. repeat rewrite andb_true_iff. tauto.
Qed.

(* The reply may arrive long after the server starts waiting for a new
   frame. Publication cannot renew the time budget for that connection. *)
Definition reuse_observation complete exact open used limit young sent now budget :=
  keep_observation_stream complete exact open && (used <? limit) && young &&
  (now <? sent + budget).

Theorem observation_reuse_before_idle complete exact open used limit young sent replied now client server :
  sent <= replied -> client <= server ->
  reuse_observation complete exact open used limit young sent now client = true ->
  complete = true /\ exact = true /\ open = true /\ used < limit /\ young = true /\
  now + (server - client) < replied + server.
Proof.
  unfold reuse_observation. repeat rewrite andb_true_iff. rewrite !Nat.ltb_lt.
  intros S B [[[K U] Y] R].
  apply observation_stream_discards_incomplete_or_recalled in K. intuition lia.
Qed.

(* The adapter compares the exact operation key in its attached view. A
   match only selects a payload: a fresh barrier and the final writer gate
   still have to permit publication. Model the logical digest as an exact
   identity; the runtime relies on the existing authenticated digest. *)
Definition publish_cached_range majority writer selected attached verified
    open root_matches range_matches (cached : list nat) :=
  match observe majority writer selected attached verified Missing with
  | Some Missing =>
      if open && root_matches && range_matches then Some cached else None
  | _ => None
  end.

Theorem cached_range_needs_fresh_barrier_and_exact_key majority writer selected attached
    verified open root_matches range_matches cached output :
  publish_cached_range majority writer selected attached verified open root_matches range_matches cached =
    Some output ->
  majority = true /\ writer = true /\ selected = attached /\ verified = true /\
  open = true /\ root_matches = true /\ range_matches = true /\ output = cached.
Proof.
  unfold publish_cached_range.
  destruct (observe majority writer selected attached verified Missing) as [[|inode size]|] eqn:H;
    try discriminate.
  pose proof (filesystem_observation_requires_majority_and_exact_selected_root
    majority writer selected attached verified Missing Missing H) as (A & B & C & D & _).
  destruct (open && root_matches && range_matches) eqn:E; [|discriminate].
  repeat rewrite andb_true_iff in E. destruct E as [[F G] I].
  intros J. inversion J. auto 10.
Qed.

Print Assumptions cached_range_needs_fresh_barrier_and_exact_key.
