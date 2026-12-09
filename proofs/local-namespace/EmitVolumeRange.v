(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import VolumeRange.
Local Open Scope string_scope.
(* The Rust host checks range overflow and authenticates metadata before entry.
   fetch appends the checked slice, reports a hole or returns an error. *)
Definition limit := take_with (fun x y => x ++ " - " ++ y)
  (fun x y => "(" ++ x ++ ").min(" ++ y ++ ")") (fun x y => x ++ " % " ++ y)
  "CHUNK" "pos" "end - pos".
Definition render := "{
    let mut pos = offset;
    let mut out = Vec::with_capacity(len);
    while pos < end {
        let ord = pos / CHUNK;
        let within = (pos % CHUNK) as usize;
        let take = " ++ limit ++ " as usize;
        if !fetch(ord, within..within + take, &mut out)? {
            out.resize(out.len() + take, 0);
        }
        pos += take as u64;
    }
    Ok(out)
}".
Set Printing Width 2000.
Redirect "volume-range" Eval vm_compute in render.
