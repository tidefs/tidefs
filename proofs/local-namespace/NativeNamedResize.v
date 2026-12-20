(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Require Import AuthenticatedMappingResize.

(* The selected layout is an extensional map of verified bytes. None inside
   the selected EOF is a hole, not an unreadable or unverifiable mapping.
   Replacing a boundary object may pad with explicit zeroes; its observation
   must agree with this map. A history of accepted range writes, if admitted,
   must already be included in the observed predecessor image. *)
Section Transition.
  Context {Byte : Type}.
  Variable zero : Byte.

  Record file := File {
    ino : nat;
    incarnation : nat;
    links : nat;
    body : @image Byte
  }.
  Record view := View {
    live : nat -> option file;
    names : nat -> option nat;
    snapshot : nat -> option file
  }.
  Definition edit f eof :=
    File (ino f) (incarnation f) (links f)
      (extend (clip (body f) (Nat.min eof (size (body f)))) eof).
  Definition choose selected (old : view) inode birth eof :=
    match selected, live old inode with
    | true, Some f =>
        if (ino f =? inode) && (incarnation f =? birth) && (0 <? links f) then
          View (fun q => if q =? inode then Some (edit f eof) else live old q)
            (names old) (snapshot old)
        else old
    | _, _ => old
    end.
  Definition phase (witness exact_graph selector : bool) :=
    witness && exact_graph && selector.
  Definition handle (v : view) id birth :=
    match live v id with
    | Some f => if (ino f =? id) && (incarnation f =? birth) then Some f else None
    | None => None
    end.

  Theorem failed_publication_keeps_view old i b eof w g s :
    w = false \/ g = false \/ s = false ->
    choose (phase w g s) old i b eof = old.
  Proof.
    intros [W|[G|S]]; unfold phase.
    - now rewrite W.
    - rewrite G. now destruct w.
    - rewrite S. now destruct w, g.
  Qed.

  Theorem stale_incarnation_cannot_resize old i b eof f :
    live old i = Some f -> incarnation f <> b -> choose true old i b eof = old.
  Proof. intros F H; apply Nat.eqb_neq in H. unfold choose; rewrite F, H.
    now destruct (ino f =? i). Qed.

  Theorem new_eof_is_exact f eof : size (body (edit f eof)) = eof.
  Proof. reflexivity. Qed.

  Theorem kept_prefix_is_exact f eof pos : pos < eof -> pos < size (body f) ->
    read_byte zero (body (edit f eof)) pos = read_byte zero (body f) pos.
  Proof.
    intros L R. unfold edit, read_byte, extend, clip; cbn [body size mapped].
    assert ((pos <? eof) = true) as A by now apply Nat.ltb_lt.
    assert ((pos <? size (body f)) = true) as B by now apply Nat.ltb_lt.
    assert ((pos <? Nat.min eof (size (body f))) = true) as C
      by (apply Nat.ltb_lt; lia). now rewrite A, B, C.
  Qed.

  Theorem extension_reads_holes f eof pos : size (body f) <= pos < eof ->
    read_byte zero (body (edit f eof)) pos = Some zero.
  Proof.
    intros [L R]; unfold edit, read_byte, extend, clip; cbn [body size mapped].
    apply Nat.ltb_lt in R. rewrite R.
    assert (Nat.min eof (size (body f)) <= pos) as H by lia.
    now rewrite (proj2 (Nat.ltb_ge _ _) H).
  Qed.

  Theorem removed_suffix_cannot_return f cut eof pos : cut <= pos < eof ->
    read_byte zero (body (edit (edit f cut) eof)) pos = Some zero.
  Proof. intros H. apply extension_reads_holes. now rewrite new_eof_is_exact. Qed.

  (* Each resolved alias and retained handle reaches the same inode and
     incarnation after the edit. The proof does not authorize retirement of
     the old graph: snapshot and independent recovery obligations still own it. *)
  Theorem selection_preserves_identity old i b eof f a :
    live old i = Some f -> ino f = i -> incarnation f = b -> 0 < links f ->
    names old a = Some i ->
    let next := choose true old i b eof in
    names next a = Some i /\ handle next i b = Some (edit f eof) /\
    links (edit f eof) = links f /\ snapshot next = snapshot old.
  Proof.
    intros F I B L N; apply Nat.ltb_lt in L.
    unfold choose; rewrite F, I, B, !Nat.eqb_refl, L; cbn [names snapshot].
    split; [exact N|]. split; [|now split].
    unfold handle. simpl. rewrite ?Nat.eqb_refl.
    cbn [edit ino incarnation]. now rewrite ?I, ?B, ?Nat.eqb_refl.
  Qed.

  Theorem other_inode_unchanged old i j b eof : i <> j ->
    live (choose true old i b eof) j = live old j.
  Proof. intros H; apply Nat.neq_sym, Nat.eqb_neq in H.
    unfold choose; destruct (live old i); [|reflexivity].
    destruct (_ && _ && _); cbn [live]; [now rewrite H|reflexivity]. Qed.
End Transition.

(* Dense predecessor: the next canonical boundary is supplied by the
   admitted grain. These statements do not prove allocation ownership. *)
Definition padding prior eof boundary := Nat.min (eof - prior) (boundary - prior).

Theorem padding_projects_exact_materialized_prefix prior eof boundary :
  prior <= eof -> prior <= boundary ->
  prior + padding prior eof boundary = Nat.min eof boundary.
Proof.
  intros E B. unfold padding.
  destruct (Nat.le_gt_cases eof boundary) as [L | G].
  - rewrite !Nat.min_l; lia.
  - rewrite !Nat.min_r; lia.
Qed.

Theorem aligned_extension_allocates_no_payload prior eof :
  padding prior eof prior = 0.
Proof. unfold padding. rewrite Nat.sub_diag. apply Nat.min_0_r. Qed.

(* Empty predecessor: skip only leading zero padding when the materialized
   prefix exceeds one write. Full grains before the first row remain absent. *)
Definition sparse_replay_skip limit head payload := head + payload - limit.

Theorem sparse_replay_fits_original_prefix limit head payload :
  0 < payload -> payload <= limit ->
  let skip := sparse_replay_skip limit head payload in
  skip <= head /\ 0 < head + payload - skip <= limit.
Proof. unfold sparse_replay_skip; lia. Qed.

Theorem sparse_replay_materializes_same_bytes (Byte : Type) (zero : Byte) head skip
    (payload : list Byte) :
  skip <= head ->
  List.repeat zero skip ++ (List.repeat zero (head - skip) ++ payload) =
  List.repeat zero head ++ payload.
Proof.
  intros H. rewrite List.app_assoc, <- List.repeat_app.
  now replace (skip + (head - skip)) with head by lia.
Qed.

Theorem sparse_write_uses_only_two_grains grain head payload :
  head < grain -> payload <= grain -> head + payload < 2 * grain.
Proof. lia. Qed.

(* The resize planner visits only verified materialized ranges. Classifying
   a straddling row by its actual endpoints is independent of alignment. *)
Definition stored_before cut (row : nat * nat) :=
  Nat.min cut (fst row + snd row) - fst row.
Definition boundary_at cut (row : nat * nat) :=
  (fst row <? cut) && (cut <? fst row + snd row).
Definition stored_prefix cut (rows : list (nat * nat)) :=
  fold_right (fun row total => stored_before cut row + total) 0 rows.

Theorem sparse_cut_in_hole_stages_no_boundary cut rows :
  Forall (fun row => cut <= fst row \/ fst row + snd row <= cut) rows ->
  List.filter (boundary_at cut) rows = nil.
Proof.
  intros H; induction H as [|r rs Gap Rest IH]; cbn [List.filter]; [reflexivity|].
  unfold boundary_at; destruct Gap as [Before|After].
  - rewrite (proj2 (Nat.ltb_ge _ _) Before); exact IH.
  - rewrite (proj2 (Nat.ltb_ge _ _) After), andb_false_r; exact IH.
Qed.

Theorem sparse_boundary_keeps_exact_row_prefix cut row :
  boundary_at cut row = true -> stored_before cut row = cut - fst row.
Proof.
  unfold boundary_at, stored_before. intros H. apply andb_true_iff in H as [_ R].
  apply Nat.ltb_lt in R. rewrite Nat.min_l; lia.
Qed.

Theorem sparse_cut_drops_all_rows_at_or_after_eof cut rows :
  Forall (fun row => cut <= fst row) rows -> stored_prefix cut rows = 0.
Proof.
  intros H; induction H as [|r rs Le Rest IH]; [reflexivity|].
  cbn [stored_prefix fold_right]. fold (stored_prefix cut rs). rewrite IH.
  unfold stored_before. pose proof (Nat.le_min_l cut (fst r + snd r)). lia.
Qed.

Theorem sparse_charge_is_stored_bytes_not_eof cut rows :
  stored_prefix cut rows <= fold_right (fun row total => snd row + total) 0 rows.
Proof.
  induction rows as [|r rs IH]; [reflexivity|].
  cbn [stored_prefix fold_right]. fold (stored_prefix cut rs).
  unfold stored_before. pose proof (Nat.le_min_r cut (fst r + snd r)). lia.
Qed.

(* Nonzero bytes, a grain crossing and a new EOF can all require positions
   in the replay. The all-zero single row uses one byte as its seed. *)
Definition replay_left seed required := fold_right Nat.min seed required.
Definition replay_right seed required := fold_right Nat.max seed required.

Theorem all_hole_replay_fits_write seed required start stop :
  start <= seed < stop ->
  Forall (fun pos => start <= pos < stop) required ->
  start <= replay_left seed required /\
  replay_left seed required <= replay_right seed required /\
  replay_right seed required < stop /\
  replay_right seed required + 1 - replay_left seed required <= stop - start.
Proof.
  intros S H. induction H as [|pos rest P R IH].
  - cbn [replay_left replay_right fold_right]; lia.
  - cbn [replay_left replay_right fold_right].
    fold (replay_left seed rest). fold (replay_right seed rest).
    destruct IH as [L [M [U W]]].
    pose proof (Nat.le_min_r pos (replay_left seed rest)).
    pose proof (Nat.le_max_r pos (replay_right seed rest)).
    assert (start <= Nat.min pos (replay_left seed rest)) by (apply Nat.min_glb; lia).
    assert (Nat.max pos (replay_right seed rest) < stop)
      by (apply Nat.max_lub_lt; lia). lia.
Qed.

Theorem all_hole_replay_contains_required seed required pos :
  pos = seed \/ In pos required ->
  replay_left seed required <= pos <= replay_right seed required.
Proof.
  induction required as [|r rs IH]; cbn [In replay_left replay_right fold_right].
  - intros [->|[]]; lia.
  - fold (replay_left seed rs). fold (replay_right seed rs).
    intros [S|[R|T]].
    + specialize (IH (or_introl S)); lia.
    + subst r; lia.
    + specialize (IH (or_intror T)); lia.
Qed.

Theorem all_hole_replay_preserves_byte (Byte : Type) (zero : Byte)
    (value : nat -> Byte) (nonzero : nat -> bool) seed required pos :
  (forall n, nonzero n = false -> value n = zero) ->
  (forall n, nonzero n = true -> n = seed \/ In n required) ->
  (if (replay_left seed required <=? pos) && (pos <=? replay_right seed required)
   then value pos else zero) = value pos.
Proof.
  intros Zero Required. destruct (nonzero pos) eqn:N.
  - specialize (Required pos N). apply all_hole_replay_contains_required in Required.
    destruct Required as [L R]; apply Nat.leb_le in L, R. now rewrite L, R.
  - rewrite (Zero pos N). now destruct (_ && _).
Qed.

Theorem all_hole_replay_keeps_eof old stop replay_stop :
  replay_stop <= stop -> (old < stop -> replay_stop = stop) ->
  Nat.max old replay_stop = Nat.max old stop.
Proof.
  intros R E. destruct (Nat.lt_ge_cases old stop) as [L|G].
  - now rewrite (E L).
  - rewrite !Nat.max_l; lia.
Qed.
