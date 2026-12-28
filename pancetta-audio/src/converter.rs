//! Sample rate conversion for audio processing
//!
//! Provides high-quality sample rate conversion to support different
//! audio hardware sample rates while maintaining FT8 compatibility.

use crate::error::{AudioError, AudioResult};
use std::collections::VecDeque;

/// Linear interpolation sample rate converter
///
/// Provides basic but efficient sample rate conversion suitable for
/// real-time audio processing with minimal CPU usage.
///
/// WARNING: This resampler performs NO anti-aliasing filtering. When
/// downsampling (e.g. 48kHz -> 12kHz), it will produce aliased output.
/// For FT8 audio decimation, use the coordinator's decimation stage
/// (`pancetta-dsp`'s FIR decimator) instead of this converter.
/// This utility is only suitable for non-critical paths such as
/// monitoring or UI-level metering.
pub struct LinearResampler {
    /// Source sample rate
    source_rate: u32,
    /// Target sample rate
    target_rate: u32,
    /// Conversion ratio (target / source)
    ratio: f64,
    /// Number of channels
    channels: u16,
    /// Previous samples for interpolation (per channel)
    prev_samples: Vec<f32>,
    /// Fractional sample position
    position: f64,
    /// Input buffer for processing
    input_buffer: VecDeque<f32>,
}

impl LinearResampler {
    /// Create a new linear resampler
    pub fn new(source_rate: u32, target_rate: u32, channels: u16) -> AudioResult<Self> {
        if source_rate == 0 || target_rate == 0 {
            return Err(AudioError::sample_rate("Sample rates must be non-zero"));
        }

        if channels == 0 {
            return Err(AudioError::sample_rate("Channel count must be non-zero"));
        }

        let ratio = target_rate as f64 / source_rate as f64;

        Ok(Self {
            source_rate,
            target_rate,
            ratio,
            channels,
            prev_samples: vec![0.0; channels as usize],
            position: 0.0,
            input_buffer: VecDeque::new(),
        })
    }

    /// Process a batch of audio samples
    pub fn process(&mut self, input: &[f32]) -> AudioResult<Vec<f32>> {
        if !input.len().is_multiple_of(self.channels as usize) {
            return Err(AudioError::sample_rate(
                "Input length must be multiple of channel count",
            ));
        }

        // Add input to buffer
        for &sample in input {
            self.input_buffer.push_back(sample);
        }

        let mut output = Vec::new();
        let frame_size = self.channels as usize;

        // Process samples frame by frame
        while self.input_buffer.len() >= frame_size * 2 {
            // Generate output samples until we need more input
            while self.position < 1.0 && self.input_buffer.len() >= frame_size * 2 {
                // Interpolate each channel
                for ch in 0..self.channels as usize {
                    let prev_idx = ch;
                    let curr_idx = ch + frame_size;

                    let prev_sample = if prev_idx < self.input_buffer.len() {
                        self.input_buffer[prev_idx]
                    } else {
                        self.prev_samples[ch]
                    };

                    let curr_sample = if curr_idx < self.input_buffer.len() {
                        self.input_buffer[curr_idx]
                    } else {
                        0.0
                    };

                    // Linear interpolation
                    let interpolated =
                        prev_sample + (curr_sample - prev_sample) * self.position as f32;
                    output.push(interpolated);
                }

                self.position += 1.0 / self.ratio;
            }

            // Move to next input frame
            if self.position >= 1.0 {
                // Save previous samples for next interpolation
                for ch in 0..self.channels as usize {
                    if ch < self.input_buffer.len() {
                        self.prev_samples[ch] = self.input_buffer[ch];
                    }
                }

                // Remove consumed frame
                for _ in 0..frame_size {
                    self.input_buffer.pop_front();
                }

                self.position -= 1.0;
            }
        }

        Ok(output)
    }

    /// Get the expected output length for a given input length
    pub fn output_length(&self, input_length: usize) -> usize {
        let input_frames = input_length / self.channels as usize;
        let output_frames = (input_frames as f64 * self.ratio).ceil() as usize;
        output_frames * self.channels as usize
    }

    /// Get the conversion ratio
    pub fn ratio(&self) -> f64 {
        self.ratio
    }

    /// Reset the resampler state
    pub fn reset(&mut self) {
        self.prev_samples.fill(0.0);
        self.position = 0.0;
        self.input_buffer.clear();
    }

    /// Get source sample rate
    pub fn source_rate(&self) -> u32 {
        self.source_rate
    }

    /// Get target sample rate
    pub fn target_rate(&self) -> u32 {
        self.target_rate
    }

    /// Check if conversion is needed
    pub fn is_passthrough(&self) -> bool {
        self.source_rate == self.target_rate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_linear_resampler_creation() {
        let resampler = LinearResampler::new(48000, 12000, 1).unwrap();
        assert_eq!(resampler.source_rate(), 48000);
        assert_eq!(resampler.target_rate(), 12000);
        assert_eq!(resampler.ratio(), 0.25);
    }

    #[test]
    fn test_linear_resampler_passthrough() {
        let resampler = LinearResampler::new(48000, 48000, 1).unwrap();
        assert!(resampler.is_passthrough());
    }

    #[test]
    fn test_linear_resampler_downsampling() {
        let mut resampler = LinearResampler::new(48000, 12000, 1).unwrap();

        // Input: 48 samples at 48kHz should produce ~12 samples at 12kHz
        let input = vec![1.0; 48];
        let output = resampler.process(&input).unwrap();

        // Should be approximately 1/4 the length
        assert!(output.len() >= 8 && output.len() <= 16);
    }

    #[test]
    fn test_linear_resampler_upsampling() {
        let mut resampler = LinearResampler::new(12000, 48000, 1).unwrap();

        // Input: 12 samples at 12kHz should produce ~48 samples at 48kHz
        let input = vec![0.5; 12];
        let output = resampler.process(&input).unwrap();

        // Should be approximately 4x the length
        assert!(output.len() >= 32 && output.len() <= 64);
    }

    #[test]
    fn test_linear_resampler_stereo() {
        let mut resampler = LinearResampler::new(48000, 12000, 2).unwrap();

        // Input: 48 samples (24 frames) at 48kHz stereo
        let input = vec![0.5; 48];
        let output = resampler.process(&input).unwrap();

        // Output should be even length (stereo)
        assert_eq!(output.len() % 2, 0);
    }

    #[test]
    fn test_error_conditions() {
        // Zero sample rates
        assert!(LinearResampler::new(0, 48000, 1).is_err());
        assert!(LinearResampler::new(48000, 0, 1).is_err());

        // Zero channels
        assert!(LinearResampler::new(48000, 12000, 0).is_err());

        // Wrong input length
        let mut resampler = LinearResampler::new(48000, 12000, 2).unwrap();
        let result = resampler.process(&[0.1, 0.2, 0.3]); // Odd length for stereo
        assert!(result.is_err());
    }
}
