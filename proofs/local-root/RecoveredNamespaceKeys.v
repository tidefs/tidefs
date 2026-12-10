From Stdlib Require Import List Arith Bool.
Import ListNotations.

(* The cold reader already verifies the selected payload's role, owning
   inode and checksum and checks the loaded state against the manifest.
   A reference records the exact key, not a row number or a guessed birth.
   Key/payload immutability and the storage seal are implementation assumptions. *)
Definition key := nat.
Definition inode := nat.
Definition role := bool.
Definition bytes := list nat.
Definition row := (key * role * inode * bytes)%type.
Definition header (r : row) := let '(k, kind, i, _) := r in (kind, i, k).
Definition recover (verify : bool) (selected : list row) :=
  if verify then map header selected else [].

Theorem recovered_key_is_from_exact_selected_row selected role_id owner identity :
  In (role_id, owner, identity) (recover true selected) ->
  exists b, In (identity, role_id, owner, b) selected.
Proof.
  simpl. rewrite in_map_iff. intros [[[[k r] i] b] [H InRow]].
  simpl in H. inversion H; subst. now exists b.
Qed.

Theorem refused_recovery_has_no_reuse_keys selected : recover false selected = [].
Proof. reflexivity. Qed.

Definition update (selected : bool) (old written : list (role * inode * key)) :=
  if selected then written ++ old else old.

Theorem failed_publication_preserves_keys old written : update false old written = old.
Proof. reflexivity. Qed.

Definition reuse (dirty exact_role exact_payload in_predecessor : bool) :=
  negb dirty && exact_role && exact_payload && in_predecessor.

Theorem reuse_requires_clean_exact_current_predecessor dirty kind payload predecessor :
  reuse dirty kind payload predecessor = true ->
  dirty = false /\ kind = true /\ payload = true /\ predecessor = true.
Proof. unfold reuse. destruct dirty, kind, payload, predecessor; simpl; intro H; try discriminate; auto. Qed.

Print Assumptions recovered_key_is_from_exact_selected_row.
Print Assumptions refused_recovery_has_no_reuse_keys.
Print Assumptions failed_publication_preserves_keys.
Print Assumptions reuse_requires_clean_exact_current_predecessor.
