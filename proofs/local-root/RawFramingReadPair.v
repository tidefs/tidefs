(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

Section Pair.
  Context {byte error : Type}.
  Variable exact_footer : error + list byte.
  Variable exact_header : error + list byte.
  Variable check_footer : list byte -> bool.
  Variable width gap : nat.

  Definition accept_footer (r : error + list byte) (next : unit -> error + list byte) :=
    match r with
    | inl e => inl e
    | inr bytes => if check_footer bytes then inr (Some (next tt)) else inr None
    end.

  Definition exact_scan := accept_footer exact_footer (fun _ => exact_header).

  Definition read_pair seen :=
    match seen with
    | None => exact_scan
    | Some bytes => accept_footer (inr (firstn width bytes))
        (fun _ => inr (skipn (width + gap) bytes))
    end.

  (* Assume stable bytes from the same opened member and selected span.
     The intervening trailer is not used as evidence for either record. *)
  Theorem joined_framing_keeps_exact_result footer trailer header :
    length footer = width -> length trailer = gap ->
    exact_footer = inr footer -> exact_header = inr header ->
    read_pair (Some (footer ++ trailer ++ header)) = exact_scan.
  Proof.
    intros F T E H; unfold read_pair, exact_scan, accept_footer.
    rewrite E, H, <- F, <- T.
    replace (firstn (length footer) (footer ++ trailer ++ header)) with footer.
    2: { rewrite firstn_app, firstn_all, Nat.sub_diag; cbn. now rewrite app_nil_r. }
    destruct (check_footer footer); [|reflexivity].
    replace (skipn (length footer + length trailer) (footer ++ trailer ++ header)) with header.
    2: { rewrite app_assoc, <- length_app, skipn_app, skipn_all, Nat.sub_diag. reflexivity. }
    reflexivity.
  Qed.

  Theorem failed_pair_replays_exact_reads : read_pair None = exact_scan.
  Proof. reflexivity. Qed.
End Pair.

Theorem pair_never_crosses_selected_span start next stop footer trailer header :
  start + footer + trailer = next -> next <= stop -> header <= stop - next ->
  start + footer + trailer + header <= stop.
Proof. lia. Qed.

Print Assumptions joined_framing_keeps_exact_result.
Print Assumptions failed_pair_replays_exact_reads.
Print Assumptions pair_never_crosses_selected_span.

Section Pack.
  Context {sector : Type}.
  Variable member_fallback : option sector.
  Variable header_matches_pin body_matches_frame : sector -> bool.
  Variable read_header read_body : option sector.

  Definition verified_pack header body :=
    match header with
    | Some h => if header_matches_pin h then
        match body tt with
        | Some b => if body_matches_frame b then Some b else member_fallback
        | None => member_fallback
        end
      else member_fallback
    | None => member_fallback
    end.

  (* Only a complete pair reaches this branch. Failure supplies no bytes;
     both exact reads remain on the same receipt-pinned descriptor. *)
  Definition read_pack pair :=
    match pair with
    | Some (h, b) => verified_pack (Some h) (fun _ => Some b)
    | None => verified_pack read_header (fun _ => read_body)
    end.

  Theorem failed_pack_pair_rechecks_exact_sectors :
    read_pack None = verified_pack read_header (fun _ => read_body).
  Proof. reflexivity. Qed.

  Theorem bad_pack_header_cannot_authorize_body h :
    header_matches_pin h = false ->
    read_header = Some h -> read_pack None = member_fallback.
  Proof. intros H E. unfold read_pack, verified_pack. now rewrite E, H. Qed.

  Theorem bad_pack_frame_falls_back h b :
    body_matches_frame b = false ->
    read_header = Some h -> read_body = Some b -> read_pack None = member_fallback.
  Proof.
    intros B H E. unfold read_pack, verified_pack.
    rewrite H. destruct (header_matches_pin h); [now rewrite E, B | reflexivity].
  Qed.
End Pack.

Print Assumptions failed_pack_pair_rechecks_exact_sectors.
Print Assumptions bad_pack_header_cannot_authorize_body.
Print Assumptions bad_pack_frame_falls_back.
