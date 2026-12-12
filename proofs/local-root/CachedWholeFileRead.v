(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Generations are coupled to complete file bytes on fill. Every intervening
   file-data or size change contributes to the whole-inode generation, even
   when a sparse extending write lies beyond the requested range. *)
Record file_view := File { generation : nat; bytes : list nat }.

Definition range (data : list nat) offset size :=
  firstn size (skipn offset data).

Definition cache_reply (cached : file_view) current offset size :=
  if (current <=? generation cached) && (offset <=? length (bytes cached))
  then Some (range (bytes cached) offset size)
  else None.

Theorem current_complete_view_is_exact cached live offset size result :
  generation cached <= generation live ->
  (generation cached = generation live -> bytes cached = bytes live) ->
  cache_reply cached (generation live) offset size = Some result ->
  result = range (bytes live) offset size.
Proof.
  intros Order Agree. unfold cache_reply.
  destruct (_ && _) eqn:valid; [|discriminate].
  apply andb_true_iff in valid as [Current _]. apply Nat.leb_le in Current.
  intros Hit; inversion Hit. now rewrite (Agree ltac:(lia)).
Qed.

Theorem completed_mutation_refuses_previous_eof cached current offset size :
  generation cached < current ->
  cache_reply cached current offset size = None.
Proof.
  intros Older. unfold cache_reply.
  now rewrite (proj2 (Nat.leb_gt current (generation cached)) Older).
Qed.

Example valid_short_read :
  cache_reply (File 9 [1; 2; 3]) 9 1 4 = Some [2; 3].
Proof. reflexivity. Qed.

(* A distant write can turn old EOF into holes inside the bounded read. *)
Example sparse_extension_rejects_old_view :
  cache_reply (File 9 [1; 2; 3]) 10 0 4 = None /\
  range [1; 2; 3; 0; 0; 0; 4] 0 4 = [1; 2; 3; 0].
Proof. split; reflexivity. Qed.

Print Assumptions current_complete_view_is_exact.
Print Assumptions completed_mutation_refuses_previous_eof.

(* Backing table storage does not authorize a read or contribute a payload
   charge. Both tables can be replaced only after the resident set drains. *)
Definition release_drained_tables {Entry : Type}
    (resident : list Entry) (buckets queue : nat) :=
  match resident with
  | [] => (resident, (0, 0))
  | _ => (resident, (buckets, queue))
  end.

Theorem release_tables_preserves_resident_set {Entry} (rows : list Entry) buckets queue :
  fst (release_drained_tables rows buckets queue) = rows.
Proof. destruct rows; reflexivity. Qed.

Theorem drained_tables_hold_no_capacity {Entry} buckets queue :
  snd (release_drained_tables ([] : list Entry) buckets queue) = (0, 0).
Proof. reflexivity. Qed.

Print Assumptions release_tables_preserves_resident_set.
Print Assumptions drained_tables_hold_no_capacity.

(* Snapshot, ordinary, and rebuild-only owners each use the same exclusive
   slot for configured retention. Refusal neither changes the selected view
   nor promotes a rebuild-only owner to a writable namespace. *)
Definition reserve (limit occupied : nat) := occupied <? limit.
Definition mounted_payload (admitted : bool) (view : file_view) offset size :=
  if admitted then cache_reply view (generation view) offset size
  else Some (range (bytes view) offset size).

Theorem full_host_denies_retention_and_preserves_read limit occupied view offset size :
  limit <= occupied ->
  reserve limit occupied = false /\
  mounted_payload (reserve limit occupied) view offset size = Some (range (bytes view) offset size).
Proof. intros H. unfold mounted_payload, reserve. rewrite (proj2 (Nat.ltb_ge _ _) H). auto. Qed.

Theorem mounted_admission_stays_within_host_limit limit occupied :
  reserve limit occupied = true -> S occupied <= limit.
Proof. unfold reserve. now rewrite Nat.ltb_lt. Qed.

Print Assumptions full_host_denies_retention_and_preserves_read.
Print Assumptions mounted_admission_stays_within_host_limit.
