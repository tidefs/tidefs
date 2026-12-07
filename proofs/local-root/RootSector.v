(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require PairEvidence.
(* A sector consists of a body followed by its checksum. The checksum
   implementation and field parser are inputs. This proof assumes no
   collision resistance: the canonical representation is compared as bytes. *)
Definition body_matches_with {S B R A} (body:S->B) (emit:R->B)
 (eq:B->B->A) (s:S) (r:R) := eq (body s) (emit r).
Section Sector.
Context {Record Body Digest:Type} (emit:Record->Body) (hash:Body->Digest).
Definition sector := (Body*Digest)%type.
Definition checksum_ok (s:sector) := snd s=hash (fst s).
Definition encode r : sector := let b:=emit r in (b,hash b).
Definition body_matches (s:sector) := body_matches_with fst emit (@eq Body) s.
Theorem checked_body_exact s r : checksum_ok s ->
 body_matches s r <-> s=encode r.
Proof. destruct s as [b d];cbv [checksum_ok body_matches body_matches_with encode fst snd].
 intros ->;split;[intros ->;reflexivity|intros [= E _];exact E]. Qed.
Lemma same_record_same_sector p b r : checksum_ok p -> checksum_ok b ->
 body_matches p r -> body_matches b r -> p=b.
Proof. intros P B R S.
 apply (checked_body_exact _ _ P) in R;apply (checked_body_exact _ _ B) in S;congruence. Qed.

(* PairEvidence runs after the two independent decodes. Blank and damaged
   observations do not supply a record or a mirror. *)
Context (eqr:forall r t:Record,{r=t}+{r<>t}) (generation:Record->nat).
Definition observed s slot := forall r, slot=PairEvidence.Present Record r ->
 checksum_ok s /\ body_matches s r.
Theorem mirror_bytes p b a z : observed p a -> observed b z ->
 PairEvidence.choose Record eqr generation a z=PairEvidence.Mirrored -> p=b.
Proof. intros P B M;apply PairEvidence.mirror_exact in M as [r [A Z]].
 destruct (P r A), (B r Z);eauto using same_record_same_sector. Qed.
End Sector.
Local Open Scope string_scope.
Definition code := body_matches_with (fun s=>s++"[..CHECKSUM]")
 (fun r=>"encode_body("++r++")") (fun a b=>a++" == "++b)
 "s" "id, generation, parent, roots".
Redirect "root-body-matches" Eval vm_compute in code.
