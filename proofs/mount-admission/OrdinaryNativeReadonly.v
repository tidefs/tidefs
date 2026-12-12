(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool.

(* Admission under custody of one clean-exported member. The lower port
   supplies an exclusive claim, a current Pool selection and a bounded
   namespace validation. This model does not prove the wire decoder,
   cryptography, raw replay, vnode lifecycle or electrical durability. *)
Section Admission.
Context {Path Dataset Bytes Digest Secret Namespace Disk : Type}.
Variable lookup : Path -> option Dataset.
Variable read_root : Dataset -> option Bytes.
Variable expected : Dataset -> Digest.
Variable digest : Bytes -> Digest.
Variable digest_equal : Digest -> Digest -> bool.
Hypothesis digest_exact : forall a b, digest_equal a b = true <-> a = b.
Variable authenticated : Secret -> Dataset -> Bytes -> bool.
Variable validate : Dataset -> Bytes -> option Namespace.

Definition admit held clean key path :=
  if held && clean then
    match lookup path with
    | Some id =>
        match read_root id with
        | Some root =>
            if digest_equal (digest root) (expected id) && authenticated key id root
            then validate id root else None
        | None => None
        end
    | None => None
    end
  else None.

Theorem native_mount_exact held clean key path ns :
  admit held clean key path = Some ns <->
  held = true /\ clean = true /\ exists id root,
    lookup path = Some id /\ read_root id = Some root /\
    digest root = expected id /\ authenticated key id root = true /\
    validate id root = Some ns.
Proof.
  split.
  - unfold admit.
    destruct (held && clean) eqn:H; [|discriminate].
    apply andb_true_iff in H as [Held Clean].
    destruct (lookup path) as [id|] eqn:Selected; [|discriminate].
    destruct (read_root id) as [root|] eqn:R; [|discriminate].
    destruct (digest_equal (digest root) (expected id) && authenticated key id root)
      eqn:Checked; [|discriminate].
    apply andb_true_iff in Checked as [D A]. apply digest_exact in D.
    intros Valid. repeat split; auto. exists id, root. auto.
  - intros (-> & -> & id & root & P & R & D & A & Valid).
    unfold admit. simpl. rewrite P, R, A, D.
    rewrite (proj2 (digest_exact _ _) eq_refl). exact Valid.
Qed.

Theorem unauthenticated_selected_root_refuses held clean key path id root :
  lookup path = Some id -> read_root id = Some root ->
  authenticated key id root = false -> admit held clean key path = None.
Proof.
  intros P R A. unfold admit. rewrite P, R, A, andb_false_r.
  now destruct (held && clean).
Qed.

Theorem invalid_selected_namespace_refuses held clean key path id root :
  lookup path = Some id -> read_root id = Some root -> validate id root = None ->
  admit held clean key path = None.
Proof.
  intros P R V. unfold admit. rewrite P, R, V.
  now destruct (held && clean), (digest_equal (digest root) (expected id) &&
    authenticated key id root).
Qed.

(* A successful read-only mount installs only volatile state. Refusal has
   the same durable effect as success: neither publishes nor repairs. *)
Definition mount_readonly held clean key path (disk : Disk) :=
  (admit held clean key path, disk).

Theorem readonly_member_unchanged held clean key path disk :
  snd (mount_readonly held clean key path disk) = disk.
Proof. reflexivity. Qed.
End Admission.
