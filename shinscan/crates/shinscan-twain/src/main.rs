//! ShinScan's TWAIN helper (DESIGN §5: TWAIN route). One process per operation, so a vendor
//! driver that hangs or crashes is killed or dies alone, and so 32-bit drivers work from a 64-bit
//! app (this same program built for i686):
//!
//! - `shinscan-twain list`: one line per source, `S\t<name>\t<manufacturer>\t<family>`.
//! - `shinscan-twain caps <name>`: lines `R` resolutions, `M` colour modes, `B` bit depths,
//!   `F` feeder, `D` duplex, `T` film (transparency), `A` area in inches.
//! - `shinscan-twain scan <name> <flatbed|adf|duplex|film> <dpi> <color|gray|bw> <bits> [x y w h]`
//!   (area in inches): `P <0..1>` progress lines; per page `I <w> <h> <channels> <bits> <dpi>
//!   <bytes>` then exactly that many bytes of samples (chunky, rows packed, 16-bit little-endian,
//!   1-bit expanded to 8); `E <kind> <message>` on failure; `D` at the end.
//!
//! The data source's own window is never shown (`ShowUI` off); a hidden window is the parent the
//! DSM wants, and its message loop carries the source's events. Transfers use memory mode, the one
//! that carries 16 bits per sample.

#[cfg(windows)]
mod ffi;
#[cfg(windows)]
mod session;

fn main() {
    #[cfg(windows)]
    std::process::exit(session::run(std::env::args().skip(1).collect()));
    #[cfg(not(windows))]
    {
        println!("E Unreachable TWAIN is only built for Windows here");
        std::process::exit(2);
    }
}
